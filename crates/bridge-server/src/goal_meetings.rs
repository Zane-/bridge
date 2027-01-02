//! Repeatable multi-agent Goal Meetings engine, autonomous kickoff/empty-queue planner,
//! daily budget auto-resume, and qualitative checklist step sign-off reconciliation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

use bridge_core::{
    AddGoalLink, AdvanceGoalMeeting, AgentDispatchSettings, AgentRole, ApprovalKind,
    ApprovalRequest, ApprovalState, BridgeError, BridgeResult, CreateGoalMeeting, CreateThread,
    DEFAULT_GOAL_MEETING_DISCUSSION_ROUNDS, DEFAULT_GOAL_MEETING_MAX_TURNS, DispatchRun,
    DispatchRunFilter, GOAL_AUTO_RESUME_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX, GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX, GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX,
    GOAL_PLAN_EXTERNAL_REF_PREFIX, GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
    GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX, GOAL_STEP_SIGNOFF_ACTION_KIND, Goal, GoalAutonomyLevel,
    GoalChecklistItem, GoalCrewMember, GoalCrewRole, GoalFilter, GoalKind, GoalLinkKind,
    GoalMeeting, GoalMeetingConfig, GoalMeetingPostMode, GoalMeetingRecap, GoalMeetingScheduleKind,
    GoalMeetingStatus, GoalMeetingTriggerKind, GoalStatus, GoalStepDecisionOutcome,
    GoalStepSubmissionStatus, HubEvent, ItemFilter, ItemStatus, Message, MessageSource,
    PostMessage, ProjectDispatchSettings, ReadMessagesFilter, SYSTEM_AUTHOR_ID,
    THREAD_TAG_GOAL_MEETING, WorkItem, goal_target_met, normalize_goal_crew, now_utc,
    parse_timestamp, thread_channel, utc_date_key, validate_meeting_agenda,
    validate_meeting_bounds, validate_meeting_title,
};
use serde::Serialize;
use serde_json::json;
use tokio::sync::{broadcast, watch};
use tracing::warn;

use crate::autopilot_health::resolve_item_author_handle;
use crate::autopilots::sanitize_untrusted_snippet;
use crate::goal_checkins::{
    compute_turns_used_today, ensure_goal_tracking_thread, format_steering_focus_section,
    is_dispatch_paused, item_matches_goal_with_parent, load_linked_entities, sanitize_title_plain,
    select_checkin_agents_for_project, trigger_goal_checkin_for_step_met,
};
use crate::state::AppState;

const MEETINGS_TICK_INTERVAL: Duration = Duration::from_secs(30);
const EMPTY_QUEUE_REPLAN_COOLDOWN_SECS: i64 = 15 * 60;
const DEFAULT_TURN_TIMEOUT_SECS: i64 = 900;
const TURN_TIMEOUT_GRACE_SECS: i64 = 120;
const NO_RUN_STARTED_TIMEOUT_SECS: i64 = 600;
const MISSING_RUN_GRACE_SECS: i64 = 120;
const CONVERGED_TOKEN: &str = "[CONVERGED]";
const DEFAULT_MEETING_TITLE: &str = "Crew Strategy Sync";

/// Options for starting a multi-agent Goal Meeting immediately (from a config or ad-hoc).
#[derive(Debug, Clone, Default)]
pub struct StartGoalMeetingOptions {
    /// Optional saved [`GoalMeetingConfig`] ID to use as template defaults.
    pub config_id: Option<String>,
    /// Override meeting title.
    pub title: Option<String>,
    /// Override agenda instructions.
    pub agenda_prompt: Option<String>,
    /// Override ordered participant list.
    pub participants: Option<Vec<GoalCrewMember>>,
    /// Override designated Scribe agent handle.
    pub scribe_agent_id: Option<String>,
    /// Override sequential discussion round count (`1..=3`).
    pub discussion_rounds: Option<u8>,
    /// Override total turn cap (`2..=20`).
    pub max_turns: Option<u32>,
    /// Override whether the Scribe Commit turn may execute board mutations.
    pub allow_actions: Option<bool>,
    /// Override where discussion turns are posted.
    pub post_mode: Option<GoalMeetingPostMode>,
    /// Override trigger kind (defaults to [`GoalMeetingTriggerKind::Manual`]).
    pub trigger_kind: Option<GoalMeetingTriggerKind>,
    /// Optional deterministic idempotency key (unique per goal).
    pub trigger_ref: Option<String>,
    /// When `true`, quietly deduplicate if another active meeting is already running.
    pub skip_if_active: bool,
}

/// Response returned when triggering an autonomous goal planning wave (`POST /api/goals/{id}/plan`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TriggerGoalPlanResult {
    /// `true` when a new planning turn or strategy meeting was started.
    pub triggered: bool,
    /// Posted `goal-plan:` message sequence number when a solo lead planning turn was triggered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_seq: Option<i64>,
    /// Active or newly created meeting ID when planning runs via a multi-agent meeting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_id: Option<String>,
}

/// Runs the background Goal Meetings, autonomous planner, daily auto-resume, and step sign-off
/// worker until `shutdown_rx` signals `true`.
pub async fn run_goal_meetings_worker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut rx = state.store.subscribe();
    let mut tick = tokio::time::interval(MEETINGS_TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate tick so startup stays quiet until the first interval elapses.
    tick.tick().await;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            event = rx.recv() => {
                match event {
                    Ok(ev) => handle_hub_event(&state, ev).await,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "goal meetings worker lagged on hub event stream");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                run_meetings_sweep_once(&state).await;
            }
        }
    }
}

/// Evaluates live hub events relevant to goal meetings, merges, and checklist step sign-offs.
pub async fn handle_hub_event(state: &AppState, event: HubEvent) {
    match event {
        HubEvent::RunUpdated(run) => on_dispatch_run_updated(state, &run).await,
        HubEvent::ItemUpdated(item) if item.status == ItemStatus::Merged => {
            on_item_merged(state, &item).await;
        }
        HubEvent::ApprovalUpdated(approval)
            if approval.kind == ApprovalKind::Decision
                && approval.state == ApprovalState::Decided
                && approval.action_kind == GOAL_STEP_SIGNOFF_ACTION_KIND =>
        {
            on_step_signoff_decided(state, &approval).await;
        }
        HubEvent::GoalUpdated { goal_id, .. } => {
            post_pending_recaps_for_goal(state, &goal_id).await;
        }
        _ => {}
    }
}

/// Executes one periodic 30s safety sweep: daily budget auto-resume, scheduled interval meetings,
/// empty-queue replanning, stale active meeting recovery, and unapplied step sign-off reconciliation.
pub async fn run_meetings_sweep_once(state: &AppState) {
    let today_utc = utc_date_key(now_utc());
    let _ = run_daily_auto_resume_for_date(state, &today_utc).await;
    run_due_interval_meetings(state).await;
    run_empty_queue_replanning(state).await;
    sweep_active_meetings(state, DEFAULT_TURN_TIMEOUT_SECS + TURN_TIMEOUT_GRACE_SECS).await;
    reconcile_unapplied_step_signoffs(state).await;
    sweep_unposted_completed_recaps(state).await;
}

/// Auto-resumes all `budget_exhausted`-paused goals with `auto_resume_daily = true` whose
/// `paused_at` UTC date is strictly before `today_utc_date` (`YYYY-MM-DD`).
pub async fn run_daily_auto_resume_for_date(state: &AppState, today_utc_date: &str) -> usize {
    let Ok(due_goals) = state
        .store
        .list_budget_paused_goals_due_for_daily_resume(today_utc_date)
        .await
    else {
        return 0;
    };
    let mut resumed = 0usize;
    for goal in due_goals {
        match state
            .store
            .auto_resume_budget_paused_goal(&goal.id, today_utc_date)
            .await
        {
            Ok(Some(active_goal)) => {
                resumed += 1;
                post_daily_auto_resume_note(state, &active_goal, today_utc_date).await;
                state.work_queue_wake.notify_one();
            }
            Ok(None) => {}
            Err(err) => {
                warn!(goal = %goal.id, error = %err, "failed to auto-resume budget-paused goal");
            }
        }
    }
    resumed
}

async fn post_daily_auto_resume_note(state: &AppState, goal: &Goal, today_utc_date: &str) {
    let thread = match ensure_goal_tracking_thread(state, goal).await {
        Ok(t) if !t.locked => t,
        _ => return,
    };
    let ext_ref = format!(
        "{GOAL_AUTO_RESUME_EXTERNAL_REF_PREFIX}{}:{today_utc_date}",
        goal.id
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &ext_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }
    let _ = state
        .store
        .post_message(PostMessage {
            project_slug: goal.project_slug.clone(),
            channel: thread_channel(&thread.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal".to_string()),
            author_role: Some(AgentRole::Agent),
            body: format!(
                "[Goal Auto-Resumed] Daily turn budget reset (UTC 00:00) — auto-resuming **{}**.",
                sanitize_title_plain(&goal.title, 120)
            ),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await;
}

// ---------------------------------------------------------------------------
// Starting & cancelling multi-agent Goal Meetings
// ---------------------------------------------------------------------------

struct ResolvedMeetingSpec {
    config_id: Option<String>,
    title: String,
    agenda_prompt: String,
    participants: Vec<GoalCrewMember>,
    scribe_agent_id: String,
    discussion_rounds: u8,
    max_turns: u32,
    allow_actions: bool,
    post_mode: GoalMeetingPostMode,
    trigger_kind: GoalMeetingTriggerKind,
    trigger_ref: String,
}

async fn resolve_meeting_spec(
    state: &AppState,
    goal: &Goal,
    actor_id: &str,
    opts: StartGoalMeetingOptions,
) -> BridgeResult<ResolvedMeetingSpec> {
    let template = if let Some(ref cid) = opts.config_id {
        let cfg = state
            .store
            .get_goal_meeting_config(cid.trim())
            .await?
            .filter(|c| c.goal_id == goal.id)
            .ok_or_else(|| BridgeError::NotFound(format!("goal meeting config '{cid}'")))?;
        Some(cfg)
    } else {
        None
    };

    let raw_title = opts
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| template.as_ref().map(|c| c.title.clone()))
        .unwrap_or_else(|| DEFAULT_MEETING_TITLE.to_string());
    let title = validate_meeting_title(&raw_title)?;

    let raw_agenda = opts
        .agenda_prompt
        .or_else(|| template.as_ref().map(|c| c.agenda_prompt.clone()))
        .unwrap_or_default();
    let agenda_prompt = validate_meeting_agenda(&raw_agenda)?;

    let discussion_rounds = opts
        .discussion_rounds
        .or_else(|| template.as_ref().map(|c| c.discussion_rounds))
        .unwrap_or(DEFAULT_GOAL_MEETING_DISCUSSION_ROUNDS);
    let max_turns = opts
        .max_turns
        .or_else(|| template.as_ref().map(|c| c.max_turns))
        .unwrap_or(DEFAULT_GOAL_MEETING_MAX_TURNS);
    validate_meeting_bounds(discussion_rounds, max_turns)?;

    let allow_actions = opts
        .allow_actions
        .or_else(|| template.as_ref().map(|c| c.allow_actions))
        .unwrap_or(true);
    let post_mode = opts
        .post_mode
        .or_else(|| template.as_ref().map(|c| c.post_mode))
        .unwrap_or(GoalMeetingPostMode::LinkedThreadWithRecap);

    let explicit_participants = opts
        .participants
        .filter(|p| !p.is_empty())
        .or_else(|| {
            template
                .as_ref()
                .map(|c| c.participants.clone())
                .filter(|p| !p.is_empty())
        })
        .unwrap_or_default();
    let participants = resolve_meeting_participants(state, goal, &explicit_participants).await?;
    if participants.is_empty() {
        return Err(BridgeError::Conflict(
            "no eligible agents available for this goal meeting".to_string(),
        ));
    }

    let explicit_scribe = opts
        .scribe_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            template
                .as_ref()
                .and_then(|c| c.scribe_agent_id.clone())
                .filter(|s| !s.trim().is_empty())
        });
    let scribe_agent_id = resolve_scribe_agent(&participants, explicit_scribe.as_deref());

    let trigger_kind = opts.trigger_kind.unwrap_or(GoalMeetingTriggerKind::Manual);
    let trigger_ref = opts
        .trigger_ref
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("manual:{}:{}", actor_id.trim(), now_utc().as_nanosecond()));

    Ok(ResolvedMeetingSpec {
        config_id: template.map(|c| c.id),
        title,
        agenda_prompt,
        participants,
        scribe_agent_id,
        discussion_rounds,
        max_turns,
        allow_actions,
        post_mode,
        trigger_kind,
        trigger_ref,
    })
}

/// Starts a new multi-agent [`GoalMeeting`] immediately, creates/links its transcript thread,
/// and posts the Round 1 Speaker 1 prompt mentioning ONLY the first speaker.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if the goal/config does not exist, or
/// [`BridgeError::Conflict`] if the goal is not active, out of budget, already has an active
/// meeting, or has no eligible participants.
pub async fn start_goal_meeting_now(
    state: &AppState,
    goal_id: &str,
    actor_id: &str,
    opts: StartGoalMeetingOptions,
) -> BridgeResult<GoalMeeting> {
    let gid = goal_id.trim();
    let goal = state
        .store
        .get_goal(gid)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{gid}'")))?;
    if goal.status != GoalStatus::Active {
        return Err(BridgeError::Conflict(format!(
            "goal '{}' is '{}'; only active goals can run a meeting",
            goal.id, goal.status
        )));
    }
    let turns_used = compute_turns_used_today(state, &goal).await;
    if turns_used >= goal.daily_turn_budget {
        return Err(BridgeError::Conflict(format!(
            "goal '{}' daily turn budget is exhausted ({turns_used}/{})",
            goal.id, goal.daily_turn_budget
        )));
    }
    if has_active_meeting_for_goal(state, &goal.id).await? {
        return Err(BridgeError::Conflict(format!(
            "goal '{}' already has an active meeting",
            goal.id
        )));
    }

    let spec = resolve_meeting_spec(state, &goal, actor_id, opts).await?;
    let transcript_thread_id = prepare_meeting_transcript_thread(state, &goal, &spec).await?;

    let created = state
        .store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: spec.config_id,
            title: spec.title,
            trigger_kind: spec.trigger_kind,
            trigger_ref: spec.trigger_ref,
            post_mode: spec.post_mode,
            transcript_thread_id: Some(transcript_thread_id),
            participants: spec.participants,
            scribe_agent_id: Some(spec.scribe_agent_id),
            agenda_prompt: spec.agenda_prompt,
            allow_actions: spec.allow_actions,
            discussion_rounds: spec.discussion_rounds,
            max_turns: spec.max_turns,
            skip_if_active: true,
        })
        .await?
        .ok_or_else(|| {
            BridgeError::Conflict(format!(
                "goal '{}' already has an active or duplicate meeting",
                goal.id
            ))
        })?;

    post_discussion_turn_prompt(state, &goal, &created).await?;
    Ok(created)
}

async fn start_goal_meeting_from_config(
    state: &AppState,
    goal: &Goal,
    cfg: &GoalMeetingConfig,
    trigger_kind: GoalMeetingTriggerKind,
    trigger_ref: String,
) -> BridgeResult<Option<GoalMeeting>> {
    if goal.status != GoalStatus::Active || has_active_meeting_for_goal(state, &goal.id).await? {
        return Ok(None);
    }
    let turns_used = compute_turns_used_today(state, goal).await;
    if turns_used >= goal.daily_turn_budget {
        return Ok(None);
    }
    let opts = StartGoalMeetingOptions {
        config_id: Some(cfg.id.clone()),
        trigger_kind: Some(trigger_kind),
        trigger_ref: Some(trigger_ref),
        skip_if_active: true,
        ..Default::default()
    };
    let spec = match resolve_meeting_spec(state, goal, SYSTEM_AUTHOR_ID, opts).await {
        Ok(s) => s,
        Err(BridgeError::Conflict(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let transcript_thread_id = prepare_meeting_transcript_thread(state, goal, &spec).await?;
    let Some(created) = state
        .store
        .create_goal_meeting(CreateGoalMeeting {
            goal_id: goal.id.clone(),
            config_id: spec.config_id,
            title: spec.title,
            trigger_kind: spec.trigger_kind,
            trigger_ref: spec.trigger_ref,
            post_mode: spec.post_mode,
            transcript_thread_id: Some(transcript_thread_id),
            participants: spec.participants,
            scribe_agent_id: Some(spec.scribe_agent_id),
            agenda_prompt: spec.agenda_prompt,
            allow_actions: spec.allow_actions,
            discussion_rounds: spec.discussion_rounds,
            max_turns: spec.max_turns,
            skip_if_active: true,
        })
        .await?
    else {
        return Ok(None);
    };
    post_discussion_turn_prompt(state, goal, &created).await?;
    Ok(Some(created))
}

async fn prepare_meeting_transcript_thread(
    state: &AppState,
    goal: &Goal,
    spec: &ResolvedMeetingSpec,
) -> BridgeResult<String> {
    let tracking = ensure_goal_tracking_thread(state, goal).await?;
    if spec.post_mode == GoalMeetingPostMode::GoalThreadInline {
        if tracking.locked {
            return Err(BridgeError::Conflict(
                "goal tracking thread is locked".to_string(),
            ));
        }
        return Ok(tracking.id);
    }

    let thread_title = format!(
        "[Meeting] {} — {}",
        sanitize_title_plain(&spec.title, 75),
        sanitize_title_plain(&goal.title, 75)
    );
    let body = build_meeting_thread_body(goal, spec);
    let thread = state
        .store
        .create_thread(CreateThread {
            project_slug: goal.project_slug.clone(),
            title: thread_title,
            category: Some("goals".to_string()),
            body,
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_model: None,
            tags: vec!["goal".to_string(), THREAD_TAG_GOAL_MEETING.to_string()],
            pinned: false,
        })
        .await?;
    let _ = state
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Thread,
            target_id: thread.id.clone(),
            checklist_item_id: None,
            created_by: SYSTEM_AUTHOR_ID.to_string(),
        })
        .await;
    Ok(thread.id)
}

/// Cancels an active [`GoalMeeting`] owned by `goal_id` and records a brief closing note.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if the meeting does not exist or belongs to another goal,
/// or [`BridgeError::Conflict`] if already completed.
pub async fn cancel_goal_meeting_now(
    state: &AppState,
    goal_id: &str,
    meeting_id: &str,
    reason: Option<&str>,
) -> BridgeResult<GoalMeeting> {
    let gid = goal_id.trim();
    let mid = meeting_id.trim();
    let existing = state
        .store
        .get_goal_meeting(mid)
        .await?
        .filter(|m| m.goal_id == gid)
        .ok_or_else(|| BridgeError::NotFound(format!("goal meeting '{mid}'")))?;
    let cancelled = state
        .store
        .cancel_goal_meeting(&existing.id, reason)
        .await?;
    if existing.status.is_active()
        && let Some(ref tid) = cancelled.transcript_thread_id
    {
        let ext_ref = format!(
            "{GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX}{}:cancelled",
            cancelled.id
        );
        let note = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Cancelled by operator.");
        let _ = state
            .store
            .post_message(PostMessage {
                project_slug: cancelled.project_slug.clone(),
                channel: thread_channel(tid),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge Goal Meeting".to_string()),
                author_role: Some(AgentRole::Agent),
                body: format!("[Meeting Cancelled] {note}"),
                mentions: Vec::new(),
                source: MessageSource::System,
                external_ref: Some(ext_ref),
            })
            .await;
    }
    Ok(cancelled)
}

// ---------------------------------------------------------------------------
// Autonomous Kickoff / Empty-Queue / Manual Planning Wave
// ---------------------------------------------------------------------------

/// Triggers a write-enabled planning wave (`POST /api/goals/{id}/plan`): launches a configured
/// multi-agent meeting when available, or posts a `goal-plan:` turn to the goal's lead agent.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if the goal does not exist, or [`BridgeError::Conflict`]
/// if the goal is not active, is in read-only `advise` mode, or has exhausted its daily budget.
pub async fn trigger_goal_plan_now(
    state: &AppState,
    goal_id: &str,
    actor_id: &str,
) -> BridgeResult<TriggerGoalPlanResult> {
    let suffix = format!("manual:{}:{}", actor_id.trim(), now_utc().as_nanosecond());
    trigger_goal_plan_inner(
        state,
        goal_id,
        GoalMeetingTriggerKind::Manual,
        &suffix,
        true,
    )
    .await
}

/// Non-failing planning wave kickoff used on goal activation (`draft -> active` with 0 open tasks).
pub(crate) async fn trigger_goal_plan_on_activate(
    state: &AppState,
    goal: &Goal,
) -> BridgeResult<TriggerGoalPlanResult> {
    let suffix = format!("activate:{}", goal.id);
    trigger_goal_plan_inner(
        state,
        &goal.id,
        GoalMeetingTriggerKind::Activate,
        &suffix,
        false,
    )
    .await
}

async fn trigger_goal_plan_inner(
    state: &AppState,
    goal_id: &str,
    trigger_kind: GoalMeetingTriggerKind,
    trigger_suffix: &str,
    strict_errors: bool,
) -> BridgeResult<TriggerGoalPlanResult> {
    let gid = goal_id.trim();
    let goal = state
        .store
        .get_goal(gid)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{gid}'")))?;
    if goal.status != GoalStatus::Active {
        return plan_guard_err(
            strict_errors,
            format!(
                "goal '{}' is '{}'; only active goals can run planning",
                goal.id, goal.status
            ),
        );
    }
    if !goal.autonomy.agent_edits || goal.autonomy.autonomy_level == GoalAutonomyLevel::Advise {
        return plan_guard_err(
            strict_errors,
            format!(
                "goal '{}' is in advise/read-only mode; enable Plan & Build or Full Auto to run planning",
                goal.id
            ),
        );
    }
    let turns_used = compute_turns_used_today(state, &goal).await;
    if turns_used >= goal.daily_turn_budget {
        return plan_guard_err(
            strict_errors,
            format!(
                "goal '{}' daily turn budget is exhausted ({turns_used}/{})",
                goal.id, goal.daily_turn_budget
            ),
        );
    }

    if let Some(active) = find_active_meeting_for_goal(state, &goal.id).await? {
        return Ok(TriggerGoalPlanResult {
            triggered: false,
            message_seq: None,
            meeting_id: Some(active.id),
        });
    }

    if let Some(cfg) = pick_planning_meeting_config(state, &goal).await? {
        let tref = format!("plan:{}:{trigger_suffix}", cfg.id);
        if let Some(meeting) =
            start_goal_meeting_from_config(state, &goal, &cfg, trigger_kind, tref).await?
        {
            return Ok(TriggerGoalPlanResult {
                triggered: true,
                message_seq: None,
                meeting_id: Some(meeting.id),
            });
        }
    }

    post_lead_goal_plan_turn(state, &goal, trigger_suffix).await
}

fn plan_guard_err(strict: bool, msg: String) -> BridgeResult<TriggerGoalPlanResult> {
    if strict {
        Err(BridgeError::Conflict(msg))
    } else {
        Ok(TriggerGoalPlanResult {
            triggered: false,
            message_seq: None,
            meeting_id: None,
        })
    }
}

async fn pick_planning_meeting_config(
    state: &AppState,
    goal: &Goal,
) -> BridgeResult<Option<GoalMeetingConfig>> {
    let configs: Vec<GoalMeetingConfig> = state
        .store
        .list_goal_meeting_configs(&goal.id)
        .await?
        .into_iter()
        .filter(|c| c.enabled)
        .collect();
    if let Some(on_empty) = configs
        .iter()
        .find(|c| c.schedule_kind == GoalMeetingScheduleKind::OnQueueEmpty)
    {
        return Ok(Some(on_empty.clone()));
    }
    for cfg in configs {
        let resolved = resolve_meeting_participants(state, goal, &cfg.participants).await?;
        if resolved.len() >= 2 {
            return Ok(Some(cfg));
        }
    }
    Ok(None)
}

async fn post_lead_goal_plan_turn(
    state: &AppState,
    goal: &Goal,
    trigger_suffix: &str,
) -> BridgeResult<TriggerGoalPlanResult> {
    let participants = resolve_meeting_participants(state, goal, &[]).await?;
    let Some(lead) = participants
        .iter()
        .find(|m| m.role == GoalCrewRole::Lead)
        .or_else(|| participants.first())
        .map(|m| m.agent_id.clone())
    else {
        return Ok(TriggerGoalPlanResult {
            triggered: false,
            message_seq: None,
            meeting_id: None,
        });
    };
    let tracking = ensure_goal_tracking_thread(state, goal).await?;
    if tracking.locked {
        return Ok(TriggerGoalPlanResult {
            triggered: false,
            message_seq: None,
            meeting_id: None,
        });
    }
    let ext_ref = format!(
        "{GOAL_PLAN_EXTERNAL_REF_PREFIX}{}:{trigger_suffix}",
        goal.id
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &ext_ref)
        .await?
    {
        return Ok(TriggerGoalPlanResult {
            triggered: false,
            message_seq: None,
            meeting_id: None,
        });
    }
    let body = render_goal_plan_prompt(state, goal, &lead).await;
    let msg = state
        .store
        .post_message(PostMessage {
            project_slug: goal.project_slug.clone(),
            channel: thread_channel(&tracking.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal Planner".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions: vec![lead],
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await?;
    Ok(TriggerGoalPlanResult {
        triggered: true,
        message_seq: Some(msg.seq),
        meeting_id: None,
    })
}

// ---------------------------------------------------------------------------
// Sequential Meeting State Machine Advancement
// ---------------------------------------------------------------------------

async fn on_dispatch_run_updated(state: &AppState, run: &DispatchRun) {
    let Ok(active) = state.store.list_active_goal_meetings().await else {
        return;
    };
    for meeting in active {
        if !run.project_slug.eq_ignore_ascii_case(&meeting.project_slug) {
            continue;
        }
        if !run.state.is_terminal() {
            if meeting.active_run_id.is_none()
                && run_matches_current_turn(state, &meeting, run).await
            {
                let _ = state
                    .store
                    .advance_goal_meeting(
                        &meeting.id,
                        AdvanceGoalMeeting {
                            active_run_id: Some(run.id.clone()),
                            ..Default::default()
                        },
                    )
                    .await;
            }
            continue;
        }
        let exact_match = meeting.active_run_id.as_deref() == Some(run.id.as_str());
        let unattached_match =
            meeting.active_run_id.is_none() && run_matches_current_turn(state, &meeting, run).await;
        if (exact_match || unattached_match)
            && let Err(err) = advance_meeting_turn(state, &meeting, Some(run)).await
        {
            warn!(meeting = %meeting.id, run = %run.id, error = %err, "failed to advance goal meeting turn");
        }
    }
}

async fn run_matches_current_turn(
    state: &AppState,
    meeting: &GoalMeeting,
    run: &DispatchRun,
) -> bool {
    let Some(ref tid) = meeting.transcript_thread_id else {
        return false;
    };
    if run.scope_key != thread_channel(tid) {
        return false;
    }
    let Some(expected_speaker) = current_expected_speaker(meeting) else {
        return false;
    };
    if !run.agent_id.eq_ignore_ascii_case(expected_speaker) {
        return false;
    }
    if current_turn_external_refs(meeting).is_empty() {
        return run.started_at >= meeting.started_at;
    }
    match find_current_turn_prompt(state, meeting).await {
        Some(prompt) => {
            if run.trigger_seq > 0 {
                run.trigger_seq >= prompt.seq
            } else {
                run.started_at >= prompt.created_at
            }
        }
        None => run.started_at >= meeting.started_at,
    }
}

fn is_hub_system_message(msg: &Message) -> bool {
    msg.source == MessageSource::System && msg.author_id.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
}

fn current_expected_speaker(meeting: &GoalMeeting) -> Option<&str> {
    match meeting.status {
        GoalMeetingStatus::Discussing => {
            let idx = usize::try_from(meeting.speaker_index).ok()?;
            meeting.participants.get(idx).map(|m| m.agent_id.as_str())
        }
        GoalMeetingStatus::Committing => meeting
            .scribe_agent_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| meeting.participants.first().map(|m| m.agent_id.as_str())),
        GoalMeetingStatus::Completed | GoalMeetingStatus::Cancelled | GoalMeetingStatus::Failed => {
            None
        }
    }
}

fn discussion_turn_external_ref(meeting_id: &str, round: u8, speaker_index: u32) -> String {
    format!("{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{meeting_id}:r{round}:s{speaker_index}")
}

fn commit_turn_external_ref(meeting: &GoalMeeting, can_mutate: bool) -> String {
    if can_mutate {
        format!("{GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX}{}", meeting.id)
    } else {
        format!(
            "{GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX}{}:commit-readonly",
            meeting.id
        )
    }
}

fn current_turn_external_refs(meeting: &GoalMeeting) -> Vec<String> {
    match meeting.status {
        GoalMeetingStatus::Discussing => vec![discussion_turn_external_ref(
            &meeting.id,
            meeting.current_round,
            meeting.speaker_index,
        )],
        GoalMeetingStatus::Committing => vec![
            commit_turn_external_ref(meeting, true),
            commit_turn_external_ref(meeting, false),
        ],
        GoalMeetingStatus::Completed | GoalMeetingStatus::Cancelled | GoalMeetingStatus::Failed => {
            Vec::new()
        }
    }
}

async fn find_current_turn_prompt(state: &AppState, meeting: &GoalMeeting) -> Option<Message> {
    for ext_ref in current_turn_external_refs(meeting) {
        if let Ok(Some(msg)) = state.store.message_by_external_ref(&ext_ref).await
            && is_hub_system_message(&msg)
        {
            return Some(msg);
        }
    }
    None
}

/// Advances an active [`GoalMeeting`] after its current speaker's turn finishes (or times out).
///
/// # Errors
/// Returns a [`BridgeError`] if store mutations or message posting fail.
pub async fn advance_meeting_turn(
    state: &AppState,
    snapshot: &GoalMeeting,
    finished_run: Option<&DispatchRun>,
) -> BridgeResult<()> {
    let Some(latest) = state.store.get_goal_meeting(&snapshot.id).await? else {
        return Ok(());
    };
    if !latest.status.is_active() {
        if latest.status == GoalMeetingStatus::Completed && latest.recap_message_seq.is_none() {
            post_pending_recap_for_meeting(state, &latest).await;
        }
        return Ok(());
    }
    if latest.status != snapshot.status
        || latest.current_round != snapshot.current_round
        || latest.speaker_index != snapshot.speaker_index
    {
        return Ok(());
    }
    if let Some(run) = finished_run
        && let Some(ref active_id) = latest.active_run_id
        && active_id != &run.id
    {
        return Ok(());
    }

    let Some(goal) = state.store.get_goal(&latest.goal_id).await? else {
        let _ = state
            .store
            .cancel_goal_meeting(&latest.id, Some("Owning goal no longer exists"))
            .await;
        return Ok(());
    };
    if goal.status != GoalStatus::Active {
        let _ = state
            .store
            .cancel_goal_meeting(&latest.id, Some("Goal is no longer active"))
            .await;
        return Ok(());
    }

    match latest.status {
        GoalMeetingStatus::Discussing => {
            advance_discussion_phase(state, &goal, &latest, finished_run).await
        }
        GoalMeetingStatus::Committing => {
            finalize_after_scribe_turn(state, &goal, &latest, finished_run).await
        }
        GoalMeetingStatus::Completed | GoalMeetingStatus::Cancelled | GoalMeetingStatus::Failed => {
            Ok(())
        }
    }
}

async fn advance_discussion_phase(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
    finished_run: Option<&DispatchRun>,
) -> BridgeResult<()> {
    let new_turns = meeting.turns_taken.saturating_add(1);
    let participant_count = u32::try_from(meeting.participants.len())
        .unwrap_or(1)
        .max(1);
    let next_speaker = meeting.speaker_index.saturating_add(1);

    let turns_used = compute_turns_used_today(state, goal).await;
    if turns_used >= goal.daily_turn_budget {
        return finalize_without_commit(
            state,
            goal,
            meeting,
            new_turns,
            "Meeting concluded early because the goal's daily turn budget was reached.",
        )
        .await;
    }

    let reached_turn_cap = new_turns.saturating_add(1) >= meeting.max_turns;
    let should_commit = if next_speaker < participant_count {
        reached_turn_cap
    } else {
        let converged = meeting.current_round >= 2
            && check_round_converged(state, meeting, meeting.current_round, finished_run).await;
        converged || meeting.current_round >= meeting.discussion_rounds || reached_turn_cap
    };

    if should_commit {
        return enter_commit_phase(state, goal, meeting, new_turns).await;
    }

    let (next_round, next_idx) = if next_speaker < participant_count {
        (meeting.current_round, next_speaker)
    } else {
        (meeting.current_round.saturating_add(1), 0)
    };

    let updated = state
        .store
        .advance_goal_meeting(
            &meeting.id,
            AdvanceGoalMeeting {
                current_round: Some(next_round),
                speaker_index: Some(next_idx),
                turns_taken: Some(new_turns),
                clear_active_run_id: true,
                ..Default::default()
            },
        )
        .await?;
    post_discussion_turn_prompt(state, goal, &updated).await
}

async fn enter_commit_phase(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
    turns_taken: u32,
) -> BridgeResult<()> {
    let updated = state
        .store
        .advance_goal_meeting(
            &meeting.id,
            AdvanceGoalMeeting {
                status: Some(GoalMeetingStatus::Committing),
                turns_taken: Some(turns_taken),
                clear_active_run_id: true,
                ..Default::default()
            },
        )
        .await?;
    post_scribe_commit_prompt(state, goal, &updated).await
}

async fn finalize_after_scribe_turn(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
    finished_run: Option<&DispatchRun>,
) -> BridgeResult<()> {
    let new_turns = meeting.turns_taken.saturating_add(1);
    let _ = state
        .store
        .advance_goal_meeting(
            &meeting.id,
            AdvanceGoalMeeting {
                turns_taken: Some(new_turns),
                clear_active_run_id: true,
                ..Default::default()
            },
        )
        .await;

    // Re-check in case the Scribe explicitly called `bridge_goal_meeting_finalize` right before exit.
    let latest = state
        .store
        .get_goal_meeting(&meeting.id)
        .await?
        .unwrap_or_else(|| meeting.clone());
    let recap = match latest.recap.clone() {
        Some(existing) if !existing.summary.trim().is_empty() => existing,
        _ => extract_fallback_recap(state, &latest, finished_run).await,
    };

    let (recap_seq, _) = post_meeting_recap_card(state, goal, &latest, &recap, new_turns).await;
    let completed = state
        .store
        .finalize_goal_meeting(&latest.id, recap.clone(), recap_seq)
        .await?;
    emit_meeting_completed_event(state, goal, &completed, &recap, new_turns, recap_seq);
    state.work_queue_wake.notify_one();
    Ok(())
}

async fn finalize_without_commit(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
    turns_taken: u32,
    note: &str,
) -> BridgeResult<()> {
    let _ = state
        .store
        .advance_goal_meeting(
            &meeting.id,
            AdvanceGoalMeeting {
                turns_taken: Some(turns_taken),
                clear_active_run_id: true,
                ..Default::default()
            },
        )
        .await;
    let recap = GoalMeetingRecap {
        summary: note.to_string(),
        ..Default::default()
    };
    let (recap_seq, _) = post_meeting_recap_card(state, goal, meeting, &recap, turns_taken).await;
    let completed = state
        .store
        .finalize_goal_meeting(&meeting.id, recap.clone(), recap_seq)
        .await?;
    emit_meeting_completed_event(state, goal, &completed, &recap, turns_taken, recap_seq);
    state.work_queue_wake.notify_one();
    Ok(())
}

fn emit_meeting_completed_event(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
    recap: &GoalMeetingRecap,
    turns_taken: u32,
    recap_seq: Option<i64>,
) {
    state.store.emit_event(HubEvent::GoalEvent {
        project_slug: goal.project_slug.clone(),
        goal_id: goal.id.clone(),
        event_kind: "meeting_completed".to_string(),
        payload: json!({
            "meeting_id": meeting.id,
            "title": meeting.title,
            "config_id": meeting.config_id,
            "trigger_kind": meeting.trigger_kind,
            "turns_taken": turns_taken,
            "recap_message_seq": recap_seq,
            "transcript_thread_id": meeting.transcript_thread_id,
            "summary": recap.summary,
            "decisions_count": recap.decisions.len(),
            "tasks_created_count": recap.tasks_created.len(),
            "blockers_count": recap.blockers.len(),
            "needs_human_count": recap.needs_human.len(),
        }),
    });
}

async fn check_round_converged(
    state: &AppState,
    meeting: &GoalMeeting,
    round: u8,
    last_finished_run: Option<&DispatchRun>,
) -> bool {
    let Some(ref tid) = meeting.transcript_thread_id else {
        return false;
    };
    if meeting.participants.is_empty() {
        return false;
    }
    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(meeting.project_slug.clone()),
            channel: Some(thread_channel(tid)),
            limit: Some(200),
            ..Default::default()
        })
        .await
        .unwrap_or_default();

    let count = meeting.participants.len();
    for (idx, participant) in meeting.participants.iter().enumerate() {
        let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
        let prompt_ref = discussion_turn_external_ref(&meeting.id, round, idx_u32);
        let Some(prompt_pos) = messages.iter().position(|m| {
            is_hub_system_message(m) && m.external_ref.as_deref() == Some(prompt_ref.as_str())
        }) else {
            return false;
        };
        let next_prompt_ref = (idx + 1 < count)
            .then(|| discussion_turn_external_ref(&meeting.id, round, idx_u32.saturating_add(1)));
        let end_pos = next_prompt_ref
            .as_deref()
            .and_then(|nref| {
                messages[prompt_pos + 1..]
                    .iter()
                    .position(|m| {
                        is_hub_system_message(m) && m.external_ref.as_deref() == Some(nref)
                    })
                    .map(|rel| prompt_pos + 1 + rel)
            })
            .unwrap_or(messages.len());

        let replied_converged = messages[prompt_pos + 1..end_pos].iter().any(|m| {
            m.author_id.eq_ignore_ascii_case(&participant.agent_id)
                && contains_converged_token(&m.body)
        });
        let summary_converged = idx + 1 == count
            && last_finished_run
                .and_then(|r| r.summary.as_deref())
                .is_some_and(contains_converged_token);
        if !replied_converged && !summary_converged {
            return false;
        }
    }
    true
}

fn contains_converged_token(text: &str) -> bool {
    text.to_ascii_uppercase().contains(CONVERGED_TOKEN)
}

// ---------------------------------------------------------------------------
// Prompts, Recap Cards & Fallback Recap Extraction
// ---------------------------------------------------------------------------

async fn post_discussion_turn_prompt(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
) -> BridgeResult<()> {
    let Some(ref tid) = meeting.transcript_thread_id else {
        return Err(BridgeError::Storage(
            "meeting missing transcript_thread_id".to_string(),
        ));
    };
    let idx = usize::try_from(meeting.speaker_index).unwrap_or(0);
    let Some(speaker) = meeting.participants.get(idx) else {
        return Err(BridgeError::Storage(
            "meeting speaker_index out of bounds".to_string(),
        ));
    };
    let ext_ref =
        discussion_turn_external_ref(&meeting.id, meeting.current_round, meeting.speaker_index);
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &ext_ref)
        .await?
    {
        return Ok(());
    }
    let body = render_discussion_prompt(goal, meeting, speaker);
    state
        .store
        .post_message(PostMessage {
            project_slug: goal.project_slug.clone(),
            channel: thread_channel(tid),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal Meeting".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions: vec![speaker.agent_id.clone()],
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await?;
    Ok(())
}

async fn post_scribe_commit_prompt(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
) -> BridgeResult<()> {
    let Some(ref tid) = meeting.transcript_thread_id else {
        return Err(BridgeError::Storage(
            "meeting missing transcript_thread_id".to_string(),
        ));
    };
    let Some(scribe) = current_expected_speaker(meeting).map(ToString::to_string) else {
        return Err(BridgeError::Storage(
            "meeting has no scribe or participant".to_string(),
        ));
    };
    let can_mutate = meeting.allow_actions
        && goal.autonomy.agent_edits
        && goal.autonomy.autonomy_level != GoalAutonomyLevel::Advise;
    let ext_ref = commit_turn_external_ref(meeting, can_mutate);
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &ext_ref)
        .await?
    {
        return Ok(());
    }
    let body = render_scribe_commit_prompt(goal, meeting, &scribe, can_mutate);
    state
        .store
        .post_message(PostMessage {
            project_slug: goal.project_slug.clone(),
            channel: thread_channel(tid),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal Meeting".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions: vec![scribe],
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await?;
    Ok(())
}

fn render_discussion_prompt(
    goal: &Goal,
    meeting: &GoalMeeting,
    speaker: &GoalCrewMember,
) -> String {
    let total = meeting.participants.len();
    let pos = meeting.speaker_index.saturating_add(1);
    let mut out = format!(
        "[Meeting Round {}/{} · Speaker {pos}/{total}] @{} (`{}`)\n\n",
        meeting.current_round, meeting.discussion_rounds, speaker.agent_id, speaker.role
    );
    let _ = writeln!(
        out,
        "**Goal:** {} (`{}`)",
        sanitize_title_plain(&goal.title, 120),
        goal.id
    );
    if let Some(focus_section) = format_steering_focus_section(goal) {
        let _ = writeln!(out, "\n{focus_section}");
    }
    if meeting.current_round == 1 && meeting.speaker_index == 0 {
        if !meeting.agenda_prompt.trim().is_empty() {
            let _ = writeln!(
                out,
                "**Agenda:** {}",
                sanitize_untrusted_snippet(&meeting.agenda_prompt, 800)
            );
        }
        out.push_str(
            "\nRead the goal context (`bridge_goal_get` and `bridge_goal_experiment_list`) and share your concrete ideas, bottlenecks, risks, and proposed milestones/tasks. This discussion round is read-only — do not edit files or mutate tasks yet.",
        );
    } else if meeting.current_round == 1 {
        out.push_str(
            "\nRead the prior speakers' replies above. Build on their ideas, challenge assumptions, highlight blockers/edge cases, and refine the concrete task split. This discussion round is read-only.",
        );
    } else {
        let _ = write!(
            out,
            "\nRead all prior replies above and converge on a concrete action plan (milestones, tasks, experiments, blockers). If you are aligned with the emerging plan and ready for the Scribe to commit it, include `{CONVERGED_TOKEN}` in your reply. This discussion round is read-only."
        );
    }
    out
}

fn render_scribe_commit_prompt(
    goal: &Goal,
    meeting: &GoalMeeting,
    scribe: &str,
    can_mutate: bool,
) -> String {
    let mut out = format!(
        "[Meeting Scribe Commit] @{scribe}\n\nDiscussion for **{}** on goal **{}** (`{}`) is complete.\n",
        sanitize_title_plain(&meeting.title, 100),
        sanitize_title_plain(&goal.title, 120),
        goal.id
    );
    if let Some(focus_section) = format_steering_focus_section(goal) {
        let _ = writeln!(out, "\n{focus_section}");
    }
    if can_mutate {
        let _ = write!(
            out,
            "\n1. Execute the agreed plan via MCP (`bridge_milestone_upsert`, `bridge_item_create`, `bridge_item_update`, `bridge_goal_link`, `bridge_goal_experiment_upsert`, `bridge_memory_remember`). Tag physical-device or manual-only checks with `needs_human: true` when creating tasks, and pass `checklist_item_id` on `bridge_goal_link` when linking tasks to qualitative checklist steps.\n\
             2. Call `bridge_goal_meeting_finalize` with `meeting_id: \"{}\"` and a structured recap (`summary`, `decisions`, `tasks_created`, `blockers`, `experiments_proposed`, `needs_human`).\n\
             3. Post a brief confirmation note here.",
            meeting.id
        );
    } else {
        out.push_str(
            "\nBoard mutations are disabled for this meeting (read-only mode). Synthesize the discussion into a clear summary with Decisions, Recommended Tasks, Blockers, and Needs Human items.",
        );
    }
    out
}

async fn render_goal_plan_prompt(state: &AppState, goal: &Goal, lead: &str) -> String {
    let (linked_items, linked_milestones) = load_linked_entities(state, goal).await;
    let open_items = linked_items
        .iter()
        .filter(|i| {
            i.archived_at.is_none()
                && matches!(
                    i.status,
                    ItemStatus::Ready | ItemStatus::InProgress | ItemStatus::InReview
                )
        })
        .count();
    let mut out = format!(
        "[Goal Plan Wave] @{lead}\n\n**Goal:** {} (`{}`)\n",
        sanitize_title_plain(&goal.title, 120),
        goal.id
    );
    if let Some(focus_section) = format_steering_focus_section(goal) {
        let _ = writeln!(out, "\n{focus_section}\n");
    }
    if !goal.statement.trim().is_empty() {
        let _ = writeln!(
            out,
            "**Statement:** {}",
            sanitize_untrusted_snippet(&goal.statement, 600)
        );
    }
    let _ = writeln!(
        out,
        "**Current state:** {} open linked item(s), {} linked milestone(s).",
        open_items,
        linked_milestones.len()
    );
    out.push_str(
        "\nThis is a write-enabled planning turn. Inspect the goal (`bridge_goal_get` and `bridge_goal_experiment_list`), break down the highest-leverage next wave into concrete milestones (`bridge_milestone_upsert`) and actionable `ready` tasks (`bridge_item_create` — tag physical-device or manual-only checks with `needs_human: true`), link them to this goal (`bridge_goal_link` — pass `checklist_item_id` when linking tasks to qualitative checklist steps), and record any experiments (`bridge_goal_experiment_upsert`) so Goal Auto-Drive can immediately start building.",
    );
    out
}

fn build_meeting_thread_body(goal: &Goal, spec: &ResolvedMeetingSpec) -> String {
    let roster = spec
        .participants
        .iter()
        .map(|m| format!("`{}` ({})", m.agent_id, m.role))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = format!(
        "Multi-agent Goal Meeting **{}** for goal **{}** (`{}`).\n\n- Participants: {roster}\n- Scribe: `{}`\n- Rounds: {} (max {} turns)\n- Board actions on commit: `{}`",
        sanitize_title_plain(&spec.title, 120),
        sanitize_title_plain(&goal.title, 120),
        goal.id,
        spec.scribe_agent_id,
        spec.discussion_rounds,
        spec.max_turns,
        spec.allow_actions
    );
    if !spec.agenda_prompt.trim().is_empty() {
        let _ = write!(out, "\n\n**Agenda**\n{}", spec.agenda_prompt.trim());
    }
    out
}

async fn extract_fallback_recap(
    state: &AppState,
    meeting: &GoalMeeting,
    finished_run: Option<&DispatchRun>,
) -> GoalMeetingRecap {
    let scribe = current_expected_speaker(meeting);
    let reply_text = load_scribe_reply_text(state, meeting, scribe, finished_run).await;
    match reply_text {
        Some(text) => parse_fallback_recap_from_text(&text),
        None => GoalMeetingRecap {
            summary: format!(
                "Meeting '{}' completed ({} turn(s)); see transcript for details.",
                sanitize_title_plain(&meeting.title, 80),
                meeting.turns_taken.saturating_add(1)
            ),
            ..Default::default()
        },
    }
}

async fn load_scribe_reply_text(
    state: &AppState,
    meeting: &GoalMeeting,
    scribe: Option<&str>,
    finished_run: Option<&DispatchRun>,
) -> Option<String> {
    if let Some(ref tid) = meeting.transcript_thread_id {
        let msgs = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some(meeting.project_slug.clone()),
                channel: Some(thread_channel(tid)),
                limit: Some(100),
                ..Default::default()
            })
            .await
            .unwrap_or_default();
        if let Some(reply_seq) = finished_run.and_then(|r| r.reply_message_seq)
            && let Some(msg) = msgs.iter().find(|m| m.seq == reply_seq)
            && !msg.body.trim().is_empty()
        {
            return Some(msg.body.clone());
        }
        if let Some(scribe_id) = scribe
            && let Some(msg) = msgs
                .iter()
                .rev()
                .find(|m| m.author_id.eq_ignore_ascii_case(scribe_id) && !m.body.trim().is_empty())
        {
            return Some(msg.body.clone());
        }
    }
    finished_run
        .and_then(|r| r.summary.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_fallback_recap_from_text(text: &str) -> GoalMeetingRecap {
    let mut recap = GoalMeetingRecap::default();
    let mut section = "";
    let mut summary_lines = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line
            .trim_start_matches('#')
            .trim()
            .trim_matches('*')
            .trim_end_matches(':')
            .trim()
            .to_ascii_lowercase();
        match lower.as_str() {
            "summary" => {
                section = "summary";
                continue;
            }
            "decisions" => {
                section = "decisions";
                continue;
            }
            "tasks" | "tasks created" | "action items" => {
                section = "tasks";
                continue;
            }
            "blockers" => {
                section = "blockers";
                continue;
            }
            "experiments" | "experiments proposed" => {
                section = "experiments";
                continue;
            }
            "needs you" | "needs human" => {
                section = "needs_human";
                continue;
            }
            _ => {}
        }
        let bullet = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .map(str::trim);
        match (section, bullet) {
            ("decisions", Some(item)) if !item.is_empty() => recap.decisions.push(item.to_string()),
            ("tasks", Some(item)) if !item.is_empty() => recap.tasks_created.push(item.to_string()),
            ("blockers", Some(item)) if !item.is_empty() => recap.blockers.push(item.to_string()),
            ("experiments", Some(item)) if !item.is_empty() => {
                recap.experiments_proposed.push(item.to_string());
            }
            ("needs_human", Some(item)) if !item.is_empty() => {
                recap.needs_human.push(item.to_string());
            }
            ("" | "summary", _) => summary_lines.push(line),
            _ => {}
        }
    }
    let summary_src = if summary_lines.is_empty() {
        text.trim().to_string()
    } else {
        summary_lines.join(" ")
    };
    recap.summary = sanitize_untrusted_snippet(&summary_src, 600);
    if recap.summary.is_empty() {
        recap.summary = "Meeting completed; see transcript for details.".to_string();
    }
    recap
}

async fn post_meeting_recap_card(
    state: &AppState,
    goal: &Goal,
    meeting: &GoalMeeting,
    recap: &GoalMeetingRecap,
    turns_taken: u32,
) -> (Option<i64>, bool) {
    let tracking = match ensure_goal_tracking_thread(state, goal).await {
        Ok(t) if !t.locked => t,
        _ => return (None, false),
    };
    let ext_ref = format!("{GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX}{}", meeting.id);
    if let Ok(Some(existing)) = state.store.message_by_external_ref(&ext_ref).await
        && is_hub_system_message(&existing)
    {
        return (Some(existing.seq), false);
    }
    let body = render_meeting_recap_card(meeting, recap, turns_taken);
    match state
        .store
        .post_message(PostMessage {
            project_slug: goal.project_slug.clone(),
            channel: thread_channel(&tracking.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal Meeting".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await
    {
        Ok(msg) => (Some(msg.seq), true),
        Err(err) => {
            warn!(meeting = %meeting.id, error = %err, "failed to post goal meeting recap card");
            (None, false)
        }
    }
}

fn render_meeting_recap_card(
    meeting: &GoalMeeting,
    recap: &GoalMeetingRecap,
    turns_taken: u32,
) -> String {
    let roster = meeting
        .participants
        .iter()
        .map(|p| sanitize_title_plain(&p.agent_id, 32))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = format!(
        "[Meeting Recap] {} ({turns_taken} turns · {roster})\n\n**Summary**\n{}",
        sanitize_title_plain(&meeting.title, 100),
        sanitize_untrusted_snippet(&recap.summary, 1_000)
    );
    append_recap_list(&mut out, "Decisions", &recap.decisions);
    append_recap_list(&mut out, "Tasks Created", &recap.tasks_created);
    append_recap_list(&mut out, "Blockers", &recap.blockers);
    if !recap.experiments_proposed.is_empty() {
        append_recap_list(
            &mut out,
            "Experiments Proposed",
            &recap.experiments_proposed,
        );
    }
    append_recap_list(&mut out, "Needs You", &recap.needs_human);
    if let Some(ref tid) = meeting.transcript_thread_id {
        let _ = write!(out, "\n\n[Full transcript](bridge://thread/{tid})");
    }
    out
}

fn append_recap_list(out: &mut String, heading: &str, items: &[String]) {
    let _ = write!(out, "\n\n**{heading}**");
    if items.is_empty() {
        out.push_str("\n- None.");
        return;
    }
    for entry in items.iter().take(12) {
        let _ = write!(out, "\n- {}", sanitize_untrusted_snippet(entry, 240));
    }
}

async fn post_pending_recaps_for_goal(state: &AppState, goal_id: &str) {
    let Ok(meetings) = state.store.list_goal_meetings(goal_id, 5).await else {
        return;
    };
    for meeting in meetings {
        if meeting.status == GoalMeetingStatus::Completed && meeting.recap_message_seq.is_none() {
            post_pending_recap_for_meeting(state, &meeting).await;
        }
    }
}

async fn post_pending_recap_for_meeting(state: &AppState, meeting: &GoalMeeting) {
    let Ok(Some(goal)) = state.store.get_goal(&meeting.goal_id).await else {
        return;
    };
    let recap = meeting.recap.clone().unwrap_or_else(|| GoalMeetingRecap {
        summary: format!(
            "Meeting '{}' completed.",
            sanitize_title_plain(&meeting.title, 80)
        ),
        ..Default::default()
    });
    if let (Some(seq), posted_new) =
        post_meeting_recap_card(state, &goal, meeting, &recap, meeting.turns_taken).await
    {
        let _ = state
            .store
            .advance_goal_meeting(
                &meeting.id,
                AdvanceGoalMeeting {
                    recap_message_seq: Some(seq),
                    ..Default::default()
                },
            )
            .await;
        if posted_new {
            emit_meeting_completed_event(
                state,
                &goal,
                meeting,
                &recap,
                meeting.turns_taken,
                Some(seq),
            );
        }
        state.work_queue_wake.notify_one();
    }
}

async fn sweep_unposted_completed_recaps(state: &AppState) {
    let Ok(goals) = state.store.list_active_goals_for_checkin().await else {
        return;
    };
    for goal in goals {
        post_pending_recaps_for_goal(state, &goal.id).await;
    }
}

// ---------------------------------------------------------------------------
// Merge Triggers, Interval Schedules, Empty-Queue Replanning & Watchdog
// ---------------------------------------------------------------------------

async fn on_item_merged(state: &AppState, item: &WorkItem) {
    state.work_queue_wake.notify_one();
    let parent_item = if let Some(ref pid) = item.parent_id {
        state.store.get_item(pid).await.ok().flatten()
    } else {
        None
    };

    let matched_goals: Vec<Goal> = state
        .store
        .list_goals(GoalFilter {
            project_slug: item.project_slug.clone(),
            status: Some(GoalStatus::Active),
        })
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|g| item_matches_goal_with_parent(g, item, parent_item.as_ref()))
        .collect();

    if !matched_goals.is_empty() {
        if promote_unblocked_backlog_dependents(state, item).await > 0 {
            state.work_queue_wake.notify_one();
        }
        for goal in &matched_goals {
            state.store.emit_event(HubEvent::GoalEvent {
                project_slug: goal.project_slug.clone(),
                goal_id: goal.id.clone(),
                event_kind: "pr_merged".to_string(),
                payload: json!({
                    "item_id": item.id,
                    "pr_number": item.pr_number,
                    "title": item.title,
                    "head_sha": item.head_sha,
                    "author_id": item.author_id,
                    "assignee_id": item.assignee_id,
                    "parent_id": item.parent_id,
                }),
            });
        }
    }

    if is_dispatch_paused(state).await {
        return;
    }

    for goal in &matched_goals {
        maybe_post_checklist_step_check(state, goal, item).await;
    }

    trigger_on_merge_meetings(state, item, parent_item.as_ref()).await;
}

async fn promote_unblocked_backlog_dependents(state: &AppState, merged_item: &WorkItem) -> usize {
    let Ok(project_items) = state
        .store
        .list_items(ItemFilter {
            project_slug: Some(merged_item.project_slug.clone()),
            ..Default::default()
        })
        .await
    else {
        return 0;
    };
    let mut just_resolved = BTreeSet::new();
    just_resolved.insert(merged_item.id.as_str());
    if let Some(ref pid) = merged_item.parent_id
        && !pid.trim().is_empty()
    {
        just_resolved.insert(pid.as_str());
    }
    let status_by_id: BTreeMap<&str, ItemStatus> = project_items
        .iter()
        .map(|i| (i.id.as_str(), i.status))
        .collect();

    let mut promoted = 0usize;
    for dep in &project_items {
        if dep.status != ItemStatus::Backlog
            || dep.needs_human
            || dep.archived_at.is_some()
            || dep.pr_number.is_some()
            || dep.external_readonly
            || dep.blocked_by.is_empty()
            || !dep
                .blocked_by
                .iter()
                .any(|bid| just_resolved.contains(bid.as_str()))
        {
            continue;
        }
        if !all_other_blockers_resolved(state, &dep.blocked_by, &just_resolved, &status_by_id).await
        {
            continue;
        }
        match state.store.promote_backlog_item_to_ready(&dep.id).await {
            Ok(Some(_)) => promoted += 1,
            Ok(None) => {}
            Err(err) => {
                warn!(item = %dep.id, merged = %merged_item.id, error = %err, "failed to promote unblocked backlog dependent");
            }
        }
    }
    promoted
}

async fn all_other_blockers_resolved(
    state: &AppState,
    blocked_by: &[String],
    just_resolved: &BTreeSet<&str>,
    status_by_id: &BTreeMap<&str, ItemStatus>,
) -> bool {
    for bid in blocked_by {
        if just_resolved.contains(bid.as_str()) {
            continue;
        }
        let resolved = match status_by_id.get(bid.as_str()).copied() {
            Some(st) => matches!(st, ItemStatus::Merged | ItemStatus::Closed),
            None => state
                .store
                .get_item(bid)
                .await
                .ok()
                .flatten()
                .is_some_and(|b| matches!(b.status, ItemStatus::Merged | ItemStatus::Closed)),
        };
        if !resolved {
            return false;
        }
    }
    true
}

async fn maybe_post_checklist_step_check(state: &AppState, goal: &Goal, item: &WorkItem) {
    if goal.kind != GoalKind::Checklist
        || !goal.autonomy.agent_edits
        || goal.autonomy.autonomy_level == GoalAutonomyLevel::Advise
    {
        return;
    }
    let unchecked: Vec<&GoalChecklistItem> = goal.checklist.iter().filter(|c| !c.done).collect();
    if unchecked.is_empty() {
        return;
    }
    if compute_turns_used_today(state, goal).await >= goal.daily_turn_budget {
        return;
    }
    let ext_ref = format!(
        "{GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX}{}:{}",
        goal.id, item.id
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &ext_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }
    let tracking = match ensure_goal_tracking_thread(state, goal).await {
        Ok(t) if !t.locked => t,
        _ => return,
    };
    let target = resolve_step_check_target(state, goal, item).await;
    let body = render_checklist_step_check_prompt(goal, item, &unchecked, target.as_deref());
    let mentions = target.into_iter().collect();
    if let Err(err) = state
        .store
        .post_message(PostMessage {
            project_slug: goal.project_slug.clone(),
            channel: thread_channel(&tracking.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions,
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await
    {
        warn!(goal = %goal.id, item = %item.id, error = %err, "failed to post checklist step-check prompt");
    }
}

fn is_safe_step_check_handle(raw: &str) -> bool {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric()
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower != "all" && lower != "github" && lower != SYSTEM_AUTHOR_ID
}

async fn resolve_step_check_target(
    state: &AppState,
    goal: &Goal,
    item: &WorkItem,
) -> Option<String> {
    let agent_settings = state
        .store
        .list_agent_dispatch_settings()
        .await
        .unwrap_or_default();
    let project_settings = state
        .store
        .list_project_dispatch_settings()
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.project_slug.eq_ignore_ascii_case(&goal.project_slug));
    if project_settings.as_ref().and_then(|p| p.enabled) == Some(false) {
        return None;
    }
    let agents = state.store.list_owner_agents().await.unwrap_or_default();
    let find_registered_eligible = |raw: &str| -> Option<String> {
        let trimmed = raw.trim();
        if !is_safe_step_check_handle(trimmed) {
            return None;
        }
        let reg = agents
            .iter()
            .find(|a| a.agent_id.trim().eq_ignore_ascii_case(trimmed))
            .map(|a| a.agent_id.trim().to_string())?;
        is_agent_eligible_for_project(
            &reg,
            &goal.project_slug,
            &agent_settings,
            project_settings.as_ref(),
        )
        .then_some(reg)
    };

    if let Some(assignee) = item.assignee_id.as_deref()
        && let Some(reg) = find_registered_eligible(assignee)
    {
        return Some(reg);
    }
    if let Some(reg) = find_registered_eligible(&item.author_id) {
        return Some(reg);
    }
    if let Some(resolved) = resolve_item_author_handle(&agents, item)
        && let Some(reg) = find_registered_eligible(&resolved)
    {
        return Some(reg);
    }

    let participants = resolve_meeting_participants(state, goal, &[])
        .await
        .unwrap_or_default();
    if let Some(lead) = participants
        .iter()
        .find(|m| m.role == GoalCrewRole::Lead)
        .or_else(|| participants.first())
    {
        return Some(lead.agent_id.clone());
    }

    [item.assignee_id.as_deref(), Some(item.author_id.as_str())]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|cand| {
            is_safe_step_check_handle(cand)
                && is_agent_eligible_for_project(
                    cand,
                    &goal.project_slug,
                    &agent_settings,
                    project_settings.as_ref(),
                )
        })
        .map(ToString::to_string)
}

fn render_checklist_step_check_prompt(
    goal: &Goal,
    item: &WorkItem,
    unchecked: &[&GoalChecklistItem],
    target: Option<&str>,
) -> String {
    let ping = target.map_or_else(String::new, |t| format!(" @{t}"));
    let pr_label = item.pr_number.map_or_else(
        || format!("`{}`", item.id),
        |n| format!("PR #{n} (`{}`)", item.id),
    );
    let mut out = format!(
        "[Checklist Step Check]{ping}\n\nMerged {pr_label} — {} — on goal **{}** (`{}`).\n",
        sanitize_untrusted_snippet(&item.title, 120),
        sanitize_title_plain(&goal.title, 120),
        goal.id
    );
    if let Some(focus_section) = format_steering_focus_section(goal) {
        let _ = writeln!(out, "\n{focus_section}");
    }
    out.push_str("\n**Remaining unchecked checklist steps:**\n");
    for step in unchecked {
        let _ = writeln!(
            out,
            "- `{}`: {}",
            step.id,
            sanitize_untrusted_snippet(&step.text, 200)
        );
    }
    out.push_str(
        "\nIf this merged PR satisfies or advances a checklist step, link the item with `checklist_item_id` via `bridge_goal_link` (if not already linked) and call `bridge_goal_step_submit` with proof/attachments when the step is ready for human verification.",
    );
    out
}

async fn trigger_on_merge_meetings(
    state: &AppState,
    item: &WorkItem,
    parent_item: Option<&WorkItem>,
) {
    let Ok(configs) = state.store.list_enabled_goal_meeting_configs().await else {
        return;
    };
    let sha_suffix = item
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("merged");
    let mut started_goals = BTreeSet::new();
    for (goal, cfg) in configs {
        if cfg.schedule_kind != GoalMeetingScheduleKind::OnMerge
            || started_goals.contains(&goal.id)
            || !goal.project_slug.eq_ignore_ascii_case(&item.project_slug)
        {
            continue;
        }
        if !item_matches_goal_with_parent(&goal, item, parent_item) {
            continue;
        }
        let trigger_ref = format!("on_merge:{}:{}:{sha_suffix}", cfg.id, item.id);
        match start_goal_meeting_from_config(
            state,
            &goal,
            &cfg,
            GoalMeetingTriggerKind::OnMerge,
            trigger_ref,
        )
        .await
        {
            Ok(Some(_)) => {
                started_goals.insert(goal.id);
            }
            Ok(None) => {}
            Err(err) => {
                warn!(goal = %goal.id, config = %cfg.id, error = %err, "on_merge goal meeting start failed");
            }
        }
    }
}

fn cross_meeting_cooldown_mins(interval_mins: u32) -> u32 {
    (interval_mins / 2).clamp(15, 60)
}

async fn cross_meeting_cooldown_elapsed(
    state: &AppState,
    goal_id: &str,
    interval_mins: u32,
    now: jiff::Timestamp,
) -> bool {
    let cooldown_secs = i64::from(cross_meeting_cooldown_mins(interval_mins)).saturating_mul(60);
    if let Ok(Some(completed_at)) = state.store.last_goal_meeting_completed_at(goal_id).await
        && let Ok(last_ts) = parse_timestamp(&completed_at)
        && (now - last_ts).as_secs() < cooldown_secs
    {
        return false;
    }
    true
}

async fn run_due_interval_meetings(state: &AppState) {
    if is_dispatch_paused(state).await {
        return;
    }
    let Ok(configs) = state.store.list_enabled_goal_meeting_configs().await else {
        return;
    };
    let mut active_goal_ids = active_meeting_goal_ids(state).await;
    let now = now_utc();
    for (goal, cfg) in configs {
        if cfg.schedule_kind != GoalMeetingScheduleKind::Interval
            || active_goal_ids.contains(&goal.id)
            || goal_target_met(&goal)
        {
            continue;
        }
        let Some(interval_mins) = cfg.interval_mins else {
            continue;
        };
        let interval_secs = i64::from(interval_mins).saturating_mul(60).max(60);
        if let Some(ref last_run) = cfg.last_run_at
            && let Ok(last_ts) = parse_timestamp(last_run)
            && (now - last_ts).as_secs() < interval_secs
        {
            continue;
        }
        if !cross_meeting_cooldown_elapsed(state, &goal.id, interval_mins, now).await {
            continue;
        }
        let bucket = now.as_second() / interval_secs;
        let trigger_ref = format!("sched:{}:{bucket}", cfg.id);
        match start_goal_meeting_from_config(
            state,
            &goal,
            &cfg,
            GoalMeetingTriggerKind::Schedule,
            trigger_ref,
        )
        .await
        {
            Ok(Some(_)) => {
                active_goal_ids.insert(goal.id);
            }
            Ok(None) => {}
            Err(err) => {
                warn!(goal = %goal.id, config = %cfg.id, error = %err, "scheduled goal meeting start failed");
            }
        }
    }
}

async fn run_empty_queue_replanning(state: &AppState) {
    if is_dispatch_paused(state).await {
        return;
    }
    let Ok(goals) = state.store.list_active_goals_for_checkin().await else {
        return;
    };
    let active_goal_ids = active_meeting_goal_ids(state).await;
    let now = now_utc();
    for goal in goals {
        if !goal.autonomy.auto_drive
            || !goal.autonomy.agent_edits
            || goal.autonomy.autonomy_level == GoalAutonomyLevel::Advise
            || goal_target_met(&goal)
            || active_goal_ids.contains(&goal.id)
        {
            continue;
        }
        let (items, _) = load_linked_entities(state, &goal).await;
        let open_count = items
            .iter()
            .filter(|i| {
                i.archived_at.is_none()
                    && matches!(
                        i.status,
                        ItemStatus::Ready | ItemStatus::InProgress | ItemStatus::InReview
                    )
            })
            .count();
        if open_count > 0 {
            continue;
        }
        if !replan_cooldown_elapsed(state, &goal, now).await {
            continue;
        }
        let bucket = now.as_second() / EMPTY_QUEUE_REPLAN_COOLDOWN_SECS;
        let suffix = format!("empty:{bucket}");
        if let Err(err) = trigger_goal_plan_inner(
            state,
            &goal.id,
            GoalMeetingTriggerKind::OnQueueEmpty,
            &suffix,
            false,
        )
        .await
        {
            warn!(goal = %goal.id, error = %err, "empty-queue goal replanning failed");
        }
    }
}

async fn replan_cooldown_elapsed(state: &AppState, goal: &Goal, now: jiff::Timestamp) -> bool {
    if let Ok(meetings) = state.store.list_goal_meetings(&goal.id, 1).await
        && let Some(last) = meetings.first()
    {
        let ts_str = last.completed_at.as_deref().unwrap_or(&last.started_at);
        if let Ok(ts) = parse_timestamp(ts_str)
            && (now - ts).as_secs() < EMPTY_QUEUE_REPLAN_COOLDOWN_SECS
        {
            return false;
        }
    }
    let Some(ref tid) = goal.thread_id else {
        return true;
    };
    let active_runs = state
        .store
        .query_dispatch_runs(DispatchRunFilter {
            project_slug: Some(goal.project_slug.clone()),
            scope_key: Some(thread_channel(tid)),
            active_only: true,
            limit: Some(5),
            ..Default::default()
        })
        .await
        .unwrap_or_default();
    if !active_runs.is_empty() {
        return false;
    }
    let recent_msgs = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(goal.project_slug.clone()),
            channel: Some(thread_channel(tid)),
            limit: Some(50),
            ..Default::default()
        })
        .await
        .unwrap_or_default();
    if let Some(last_plan) = recent_msgs.iter().rev().find(|m| {
        is_hub_system_message(m)
            && m.external_ref
                .as_deref()
                .is_some_and(|r| r.starts_with(GOAL_PLAN_EXTERNAL_REF_PREFIX))
    }) && let Ok(ts) = parse_timestamp(&last_plan.created_at)
        && (now - ts).as_secs() < EMPTY_QUEUE_REPLAN_COOLDOWN_SECS
    {
        return false;
    }
    true
}

/// Checks active meetings for missed terminal runs or timed-out speaker turns and advances them.
pub async fn sweep_active_meetings(state: &AppState, stale_turn_secs: i64) {
    let Ok(active) = state.store.list_active_goal_meetings().await else {
        return;
    };
    let now = now_utc();
    for meeting in active {
        if let Err(err) = check_single_active_meeting(state, &meeting, now, stale_turn_secs).await {
            warn!(meeting = %meeting.id, error = %err, "active meeting watchdog error");
        }
    }
}

async fn check_single_active_meeting(
    state: &AppState,
    meeting: &GoalMeeting,
    now: jiff::Timestamp,
    stale_turn_secs: i64,
) -> BridgeResult<()> {
    let Some(goal) = state.store.get_goal(&meeting.goal_id).await? else {
        let _ = state
            .store
            .cancel_goal_meeting(&meeting.id, Some("Owning goal deleted"))
            .await;
        return Ok(());
    };
    if goal.status != GoalStatus::Active {
        let _ = state
            .store
            .cancel_goal_meeting(&meeting.id, Some("Goal is no longer active"))
            .await;
        return Ok(());
    }

    if let Some(ref run_id) = meeting.active_run_id {
        match state.store.get_dispatch_run(run_id).await? {
            Some(run) if run.state.is_terminal() => {
                advance_meeting_turn(state, meeting, Some(&run)).await?;
            }
            Some(run) => {
                let elapsed = parse_timestamp(&run.started_at).map_or(0, |ts| (now - ts).as_secs());
                if elapsed >= stale_turn_secs {
                    post_missed_turn_note(state, meeting, "Turn timed out; advancing meeting.")
                        .await;
                    advance_meeting_turn(state, meeting, None).await?;
                }
            }
            None => {
                let elapsed = last_turn_prompt_age_secs(state, meeting, now).await;
                if elapsed >= MISSING_RUN_GRACE_SECS {
                    post_missed_turn_note(
                        state,
                        meeting,
                        "Tracked run disappeared; advancing meeting.",
                    )
                    .await;
                    advance_meeting_turn(state, meeting, None).await?;
                }
            }
        }
        return Ok(());
    }

    // No `active_run_id` attached yet: inspect runs on the transcript thread scope.
    if let Some(ref tid) = meeting.transcript_thread_id
        && let Some(expected_speaker) = current_expected_speaker(meeting)
    {
        let runs = state
            .store
            .query_dispatch_runs(DispatchRunFilter {
                project_slug: Some(meeting.project_slug.clone()),
                agent_id: Some(expected_speaker.to_string()),
                scope_key: Some(thread_channel(tid)),
                limit: Some(10),
                ..Default::default()
            })
            .await
            .unwrap_or_default();
        for run in &runs {
            if !run_matches_current_turn(state, meeting, run).await {
                continue;
            }
            if run.state.is_terminal() {
                advance_meeting_turn(state, meeting, Some(run)).await?;
                return Ok(());
            }
            let _ = state
                .store
                .advance_goal_meeting(
                    &meeting.id,
                    AdvanceGoalMeeting {
                        active_run_id: Some(run.id.clone()),
                        ..Default::default()
                    },
                )
                .await;
            return Ok(());
        }
    }

    let wait_limit = stale_turn_secs.min(NO_RUN_STARTED_TIMEOUT_SECS);
    if last_turn_prompt_age_secs(state, meeting, now).await >= wait_limit {
        post_missed_turn_note(
            state,
            meeting,
            "Speaker did not pick up turn before timeout; advancing meeting.",
        )
        .await;
        advance_meeting_turn(state, meeting, None).await?;
    }
    Ok(())
}

async fn last_turn_prompt_age_secs(
    state: &AppState,
    meeting: &GoalMeeting,
    now: jiff::Timestamp,
) -> i64 {
    let prompt_ts = find_current_turn_prompt(state, meeting)
        .await
        .map(|m| m.created_at);
    let ref_ts = prompt_ts.as_deref().unwrap_or(&meeting.started_at);
    parse_timestamp(ref_ts).map_or(0, |ts| (now - ts).as_secs())
}

async fn post_missed_turn_note(state: &AppState, meeting: &GoalMeeting, note: &str) {
    let Some(ref tid) = meeting.transcript_thread_id else {
        return;
    };
    let ext_ref = format!(
        "{GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX}{}:r{}:s{}:{}",
        meeting.id,
        meeting.current_round,
        meeting.speaker_index,
        meeting.status.as_str()
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &ext_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }
    let speaker = current_expected_speaker(meeting).unwrap_or("agent");
    let _ = state
        .store
        .post_message(PostMessage {
            project_slug: meeting.project_slug.clone(),
            channel: thread_channel(tid),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal Meeting".to_string()),
            author_role: Some(AgentRole::Agent),
            body: format!("[Meeting Watchdog] `{speaker}` — {note}"),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await;
}

// ---------------------------------------------------------------------------
// Checklist Step Sign-off Decision Reconciliation
// ---------------------------------------------------------------------------

async fn on_step_signoff_decided(state: &AppState, approval: &ApprovalRequest) {
    if approval.requester_id != SYSTEM_AUTHOR_ID {
        return;
    }
    reconcile_step_signoff_decision(state, &approval.id).await;
}

async fn reconcile_unapplied_step_signoffs(state: &AppState) {
    let Ok(ids) = state
        .store
        .list_unapplied_goal_step_signoff_decisions()
        .await
    else {
        return;
    };
    for approval_id in ids {
        reconcile_step_signoff_decision(state, &approval_id).await;
    }
}

/// Applies one decided `goal_step_signoff` Decision card, posting iteration feedback on
/// `ChangesRequested` or triggering a goal check-in when `Approved` completes every step.
pub async fn reconcile_step_signoff_decision(state: &AppState, approval_id: &str) {
    let outcome = match state
        .store
        .apply_goal_step_signoff_decision(approval_id)
        .await
    {
        Ok(Some(out)) => out,
        Ok(None) => return,
        Err(err) => {
            warn!(approval = %approval_id, error = %err, "failed to apply goal step signoff decision");
            return;
        }
    };
    match outcome.submission.status {
        GoalStepSubmissionStatus::ChangesRequested => {
            post_step_feedback_wakeup(state, &outcome).await;
        }
        GoalStepSubmissionStatus::Approved => {
            if outcome.target_met && outcome.goal.status == GoalStatus::Active {
                trigger_goal_checkin_for_step_met(state, &outcome.goal, &outcome.submission.id)
                    .await;
            }
        }
        GoalStepSubmissionStatus::PendingReview | GoalStepSubmissionStatus::Deferred => {}
    }
}

async fn post_step_feedback_wakeup(state: &AppState, outcome: &GoalStepDecisionOutcome) {
    let ext_ref = format!(
        "{GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX}{}",
        outcome.submission.id
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &ext_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }
    let tracking = match ensure_goal_tracking_thread(state, &outcome.goal).await {
        Ok(t) if !t.locked => t,
        _ => return,
    };
    let mentions =
        resolve_step_feedback_mentions(state, &outcome.goal, &outcome.submission.submitted_by)
            .await;
    let step_text = outcome
        .goal
        .checklist
        .iter()
        .find(|i| i.id == outcome.submission.checklist_item_id)
        .map_or(outcome.submission.checklist_item_id.as_str(), |i| {
            i.text.as_str()
        });
    let notes = outcome
        .submission
        .reviewer_notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Reviewer requested further iteration before sign-off.");
    let pings = mentions
        .iter()
        .map(|m| format!("@{m}"))
        .collect::<Vec<_>>()
        .join(", ");
    let body = format!(
        "[Step Iteration Requested] {}\n\n**Checklist step:** {} (`{}`)\n**Reviewer feedback:** {}\n\n{} — please iterate on this step, address the reviewer's feedback, and re-submit via `bridge_goal_step_submit` once verified.",
        sanitize_title_plain(&outcome.goal.title, 120),
        sanitize_untrusted_snippet(step_text, 240),
        outcome.submission.checklist_item_id,
        sanitize_untrusted_snippet(notes, 1_000),
        if pings.is_empty() {
            "Goal crew".to_string()
        } else {
            pings
        }
    );
    let _ = state
        .store
        .post_message(PostMessage {
            project_slug: outcome.goal.project_slug.clone(),
            channel: thread_channel(&tracking.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Goal Review".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions,
            source: MessageSource::System,
            external_ref: Some(ext_ref),
        })
        .await;
}

fn push_unique_mention(mentions: &mut Vec<String>, seen: &mut BTreeSet<String>, handle: &str) {
    let trimmed = handle.trim();
    if !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
        && seen.insert(trimmed.to_ascii_lowercase())
    {
        mentions.push(trimmed.to_string());
    }
}

async fn resolve_step_feedback_mentions(
    state: &AppState,
    goal: &Goal,
    submitted_by: &str,
) -> Vec<String> {
    let mut mentions = Vec::new();
    let mut seen = BTreeSet::new();

    if !goal.autonomy.crew.is_empty() {
        for lead in goal
            .autonomy
            .crew
            .iter()
            .filter(|m| m.role == GoalCrewRole::Lead)
        {
            push_unique_mention(&mut mentions, &mut seen, &lead.agent_id);
        }
        for member in &goal.autonomy.crew {
            if mentions.len() >= 2 {
                break;
            }
            push_unique_mention(&mut mentions, &mut seen, &member.agent_id);
        }
    } else if let Ok(participants) = resolve_meeting_participants(state, goal, &[]).await {
        for p in participants.iter().take(2) {
            push_unique_mention(&mut mentions, &mut seen, &p.agent_id);
        }
    }

    if mentions.is_empty()
        || (!submitted_by.trim().is_empty()
            && !submitted_by.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
            && mentions.len() < 2)
    {
        push_unique_mention(&mut mentions, &mut seen, submitted_by);
    }
    mentions
}

// ---------------------------------------------------------------------------
// Participant & Scribe Resolution Helpers
// ---------------------------------------------------------------------------

async fn resolve_meeting_participants(
    state: &AppState,
    goal: &Goal,
    explicit: &[GoalCrewMember],
) -> BridgeResult<Vec<GoalCrewMember>> {
    let agent_settings = state
        .store
        .list_agent_dispatch_settings()
        .await
        .unwrap_or_default();
    let project_settings = state
        .store
        .list_project_dispatch_settings()
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.project_slug.eq_ignore_ascii_case(&goal.project_slug));

    if project_settings.as_ref().and_then(|p| p.enabled) == Some(false) {
        return Ok(Vec::new());
    }

    let chosen = if !explicit.is_empty() {
        normalize_goal_crew(explicit.to_vec())?
    } else if !goal.autonomy.crew.is_empty() {
        normalize_goal_crew(goal.autonomy.crew.clone())?
    } else {
        let agents = state.store.list_owner_agents().await.unwrap_or_default();
        let selected = select_checkin_agents_for_project(
            &agents,
            &goal.project_slug,
            &agent_settings,
            project_settings.as_ref(),
        );
        return Ok(selected
            .into_iter()
            .enumerate()
            .map(|(i, agent_id)| GoalCrewMember {
                agent_id,
                role: if i == 0 {
                    GoalCrewRole::Lead
                } else {
                    GoalCrewRole::Critic
                },
            })
            .collect());
    };

    Ok(chosen
        .into_iter()
        .filter(|m| {
            is_agent_eligible_for_project(
                &m.agent_id,
                &goal.project_slug,
                &agent_settings,
                project_settings.as_ref(),
            )
        })
        .collect())
}

fn is_agent_eligible_for_project(
    agent_id: &str,
    project_slug: &str,
    agent_settings: &[AgentDispatchSettings],
    project_settings: Option<&ProjectDispatchSettings>,
) -> bool {
    let id = agent_id.trim();
    if id.is_empty() || id.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID) {
        return false;
    }
    if let Some(allowed) = project_settings
        .and_then(|p| p.allowed_agents.as_deref())
        .filter(|list| !list.is_empty())
        && !allowed.iter().any(|x| x.eq_ignore_ascii_case(id))
    {
        return false;
    }
    if let Some(setting) = agent_settings
        .iter()
        .find(|s| s.agent_id.eq_ignore_ascii_case(id))
    {
        if setting.enabled == Some(false) {
            return false;
        }
        if !project_slug.is_empty()
            && let Some(ref projs) = setting.allowed_projects
            && !projs.is_empty()
            && !projs.iter().any(|p| p.eq_ignore_ascii_case(project_slug))
        {
            return false;
        }
    }
    true
}

fn resolve_scribe_agent(participants: &[GoalCrewMember], explicit_scribe: Option<&str>) -> String {
    if let Some(scribe) = explicit_scribe.map(str::trim).filter(|s| !s.is_empty()) {
        return scribe.to_string();
    }
    if let Some(lead) = participants.iter().find(|m| m.role == GoalCrewRole::Lead) {
        return lead.agent_id.clone();
    }
    participants
        .first()
        .map_or_else(String::new, |m| m.agent_id.clone())
}

async fn has_active_meeting_for_goal(state: &AppState, goal_id: &str) -> BridgeResult<bool> {
    Ok(find_active_meeting_for_goal(state, goal_id)
        .await?
        .is_some())
}

async fn find_active_meeting_for_goal(
    state: &AppState,
    goal_id: &str,
) -> BridgeResult<Option<GoalMeeting>> {
    Ok(state
        .store
        .list_active_goal_meetings()
        .await?
        .into_iter()
        .find(|m| m.goal_id == goal_id))
}

async fn active_meeting_goal_ids(state: &AppState) -> BTreeSet<String> {
    state
        .store
        .list_active_goal_meetings()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.goal_id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fallback_recap_extracts_sections() {
        let raw = "\
Summary:
Aligned on benchmark caching and query pruning.

**Decisions**
- Add LRU query cache
- Skip redundant full scans

**Tasks Created**
- Implement cache layer
- Add regression benchmark

**Blockers**
- Waiting on fixture dataset

**Needs You**
- Confirm cache TTL limit
";
        let recap = parse_fallback_recap_from_text(raw);
        assert!(recap.summary.contains("Aligned on benchmark caching"));
        assert_eq!(
            recap.decisions,
            vec!["Add LRU query cache", "Skip redundant full scans"]
        );
        assert_eq!(
            recap.tasks_created,
            vec!["Implement cache layer", "Add regression benchmark"]
        );
        assert_eq!(recap.blockers, vec!["Waiting on fixture dataset"]);
        assert_eq!(recap.needs_human, vec!["Confirm cache TTL limit"]);
    }

    #[test]
    fn resolve_scribe_prefers_explicit_then_lead_then_first() {
        let participants = vec![
            GoalCrewMember {
                agent_id: "builder-1".into(),
                role: GoalCrewRole::Builder,
            },
            GoalCrewMember {
                agent_id: "lead-1".into(),
                role: GoalCrewRole::Lead,
            },
        ];
        assert_eq!(
            resolve_scribe_agent(&participants, Some("critic-1")),
            "critic-1"
        );
        assert_eq!(resolve_scribe_agent(&participants, None), "lead-1");
        let no_lead = vec![GoalCrewMember {
            agent_id: "builder-1".into(),
            role: GoalCrewRole::Builder,
        }];
        assert_eq!(resolve_scribe_agent(&no_lead, None), "builder-1");
    }

    #[test]
    fn contains_converged_token_matches_case_insensitively() {
        assert!(contains_converged_token("Looks solid! [CONVERGED]"));
        assert!(contains_converged_token("agreed [converged]"));
        assert!(!contains_converged_token("Still debating the approach."));
    }

    #[test]
    fn cross_meeting_cooldown_mins_clamps_between_15_and_60() {
        assert_eq!(cross_meeting_cooldown_mins(10), 15);
        assert_eq!(cross_meeting_cooldown_mins(30), 15);
        assert_eq!(cross_meeting_cooldown_mins(60), 30);
        assert_eq!(cross_meeting_cooldown_mins(90), 45);
        assert_eq!(cross_meeting_cooldown_mins(120), 60);
        assert_eq!(cross_meeting_cooldown_mins(240), 60);
    }

    #[test]
    fn safe_step_check_handle_rejects_broadcast_and_system_handles() {
        assert!(is_safe_step_check_handle("lead-a"));
        assert!(is_safe_step_check_handle("builder_1"));
        assert!(!is_safe_step_check_handle("all"));
        assert!(!is_safe_step_check_handle("ALL"));
        assert!(!is_safe_step_check_handle("bridge"));
        assert!(!is_safe_step_check_handle("github"));
        assert!(!is_safe_step_check_handle("@lead-a"));
        assert!(!is_safe_step_check_handle("two words"));
    }
}
