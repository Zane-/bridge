//! Idempotent `SQLite` schema, pragmas, and additive column migrations.

use std::collections::BTreeSet;

use bridge_core::BridgeResult;
use rusqlite::Connection;

use crate::helpers::map_sqlite_err;

const PRAGMAS_SQL: &str = "
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA synchronous = NORMAL;
";

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    repo TEXT,
    default_branch TEXT NOT NULL DEFAULT 'main',
    goal TEXT NOT NULL DEFAULT '',
    codepaths_json TEXT NOT NULL DEFAULT '[]',
    conventions TEXT NOT NULL DEFAULT '',
    discord_channel_id TEXT,
    discord_webhook_url TEXT,
    icon_content_type TEXT,
    icon_data BLOB,
    icon_version TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agents (
    agent_id TEXT PRIMARY KEY NOT NULL,
    display_name TEXT NOT NULL,
    model TEXT NOT NULL DEFAULT '',
    environment TEXT NOT NULL DEFAULT '',
    capabilities_json TEXT NOT NULL DEFAULT '[]',
    avatar_url TEXT,
    avatar_content_type TEXT,
    avatar_data BLOB,
    avatar_version TEXT,
    last_seen_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS work_items (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    external_id TEXT,
    title TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    priority TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    author_id TEXT NOT NULL,
    author_model TEXT,
    assignee_id TEXT,
    claimed_at TEXT,
    lease_expires_at TEXT,
    lease_note TEXT,
    claim_scope TEXT,
    claim_session TEXT,
    pr_number INTEGER,
    pr_url TEXT,
    pr_state TEXT,
    branch TEXT,
    head_sha TEXT,
    checks_status TEXT,
    is_draft INTEGER NOT NULL DEFAULT 0,
    is_fork INTEGER NOT NULL DEFAULT 0,
    parent_id TEXT,
    blocked_by_json TEXT NOT NULL DEFAULT '[]',
    acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
    external_readonly INTEGER NOT NULL DEFAULT 0,
    needs_human INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_work_items_project_pr
    ON work_items (project_slug, pr_number)
    WHERE pr_number IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_work_items_project_status
    ON work_items (project_slug, status, priority, created_at);

CREATE INDEX IF NOT EXISTS idx_work_items_assignee
    ON work_items (assignee_id)
    WHERE assignee_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS reviews (
    id TEXT PRIMARY KEY NOT NULL,
    item_id TEXT NOT NULL,
    reviewer_id TEXT NOT NULL,
    reviewer_model TEXT,
    head_sha TEXT NOT NULL,
    verdict TEXT NOT NULL,
    summary TEXT NOT NULL,
    findings_json TEXT NOT NULL DEFAULT '[]',
    github_comment_url TEXT,
    created_at TEXT NOT NULL,
    from_github_sync INTEGER,
    FOREIGN KEY (item_id) REFERENCES work_items(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_reviews_item_created
    ON reviews (item_id, created_at, id);

CREATE INDEX IF NOT EXISTS idx_reviews_item_sha_verdict
    ON reviews (item_id, head_sha, verdict);

CREATE TABLE IF NOT EXISTS review_finding_updates (
    review_id TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
    finding_index INTEGER NOT NULL,
    state TEXT NOT NULL,
    note TEXT,
    updated_by TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (review_id, finding_index)
);

CREATE TABLE IF NOT EXISTS resource_locks (
    project_slug TEXT NOT NULL,
    resource TEXT NOT NULL,
    holder_id TEXT NOT NULL,
    reason TEXT,
    acquired_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, resource)
);

CREATE INDEX IF NOT EXISTS idx_resource_locks_expires_at
    ON resource_locks (expires_at);

CREATE TABLE IF NOT EXISTS messages (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    project_slug TEXT NOT NULL,
    channel TEXT NOT NULL,
    author_id TEXT NOT NULL,
    author_display TEXT,
    author_role TEXT,
    body TEXT NOT NULL,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    source TEXT NOT NULL,
    external_ref TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    quiet INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    origin_json TEXT,
    dispatch_run_id TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_external_ref
    ON messages (external_ref)
    WHERE external_ref IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_messages_project_channel_seq
    ON messages (project_slug, channel, seq);

CREATE TABLE IF NOT EXISTS message_reads (
    message_seq INTEGER NOT NULL REFERENCES messages(seq) ON DELETE CASCADE,
    reader_id TEXT NOT NULL,
    read_at TEXT NOT NULL,
    PRIMARY KEY (message_seq, reader_id)
);

CREATE INDEX IF NOT EXISTS idx_message_reads_seq
    ON message_reads (message_seq, read_at ASC);

CREATE INDEX IF NOT EXISTS idx_message_reads_read_at
    ON message_reads (read_at ASC, message_seq ASC);

CREATE TABLE IF NOT EXISTS messages_not_started (
    message_seq INTEGER NOT NULL REFERENCES messages(seq) ON DELETE CASCADE,
    agent_id TEXT NOT NULL,
    shown_on INTEGER NOT NULL,
    reason TEXT NOT NULL,
    until TEXT,
    since TEXT NOT NULL,
    PRIMARY KEY (message_seq, agent_id)
);

CREATE INDEX IF NOT EXISTS idx_messages_not_started_shown_on
    ON messages_not_started (shown_on);

CREATE TABLE IF NOT EXISTS forum_threads (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    title TEXT NOT NULL,
    category TEXT NOT NULL DEFAULT 'general',
    body TEXT NOT NULL DEFAULT '',
    author_id TEXT NOT NULL,
    author_model TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    locked INTEGER NOT NULL DEFAULT 0,
    archived_at TEXT,
    wake_mode TEXT NOT NULL DEFAULT 'direct_mentions',
    tags_json TEXT NOT NULL DEFAULT '[]',
    reply_count INTEGER NOT NULL DEFAULT 0,
    last_activity_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_forum_threads_project_activity
    ON forum_threads (project_slug, pinned DESC, last_activity_at DESC, id ASC);

CREATE INDEX IF NOT EXISTS idx_forum_threads_project_category
    ON forum_threads (project_slug, category, pinned DESC, last_activity_at DESC);

CREATE TABLE IF NOT EXISTS api_tokens (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    role TEXT NOT NULL,
    token_prefix TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    revoked_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_api_tokens_prefix_active
    ON api_tokens (token_prefix)
    WHERE revoked_at IS NULL;

CREATE TABLE IF NOT EXISTS members (
    id TEXT PRIMARY KEY NOT NULL,
    display_name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    revoked_at TEXT,
    daily_turn_limit INTEGER
);

CREATE TABLE IF NOT EXISTS project_memberships (
    member_id TEXT NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    role TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (member_id, project_slug)
);

CREATE INDEX IF NOT EXISTS idx_project_memberships_project
    ON project_memberships (project_slug);

CREATE TABLE IF NOT EXISTS delegation_grants (
    member_id TEXT NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (member_id, project_slug)
);

-- Whom a member lets hand work to their own agents. `grantee_id` is a member ID, or `owner` for
-- the hub owner.
CREATE TABLE IF NOT EXISTS member_work_grants (
    owner_id TEXT NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    grantee_id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (owner_id, project_slug, grantee_id)
);

CREATE TABLE IF NOT EXISTS delegated_branches (
    project_slug TEXT NOT NULL,
    branch TEXT NOT NULL,
    PRIMARY KEY (project_slug, branch)
);

CREATE TABLE IF NOT EXISTS delegated_scopes (
    project_slug TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    PRIMARY KEY (project_slug, scope_key)
);

CREATE TABLE IF NOT EXISTS delegated_reviews (
    item_id TEXT NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
    head_sha TEXT NOT NULL,
    reviewer_id TEXT NOT NULL,
    PRIMARY KEY (item_id, head_sha, reviewer_id)
);

CREATE TABLE IF NOT EXISTS project_invites (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    role TEXT NOT NULL,
    code_prefix TEXT NOT NULL,
    code_hash TEXT NOT NULL UNIQUE,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    revoked_at TEXT,
    redeemed_at TEXT,
    redeemed_member_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_project_invites_project
    ON project_invites (project_slug, created_at);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    uploader_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    data BLOB NOT NULL,
    created_at TEXT NOT NULL,
    archived_at TEXT,
    blob_path TEXT,
    includes_private_activity INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_attachments_project_created
    ON attachments (project_slug, created_at DESC);

CREATE TABLE IF NOT EXISTS daily_reports (
    project_slug TEXT NOT NULL,
    report_date TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    attachment_id TEXT NOT NULL,
    summary TEXT NOT NULL,
    window_start TEXT NOT NULL,
    window_end TEXT NOT NULL,
    channel TEXT NOT NULL DEFAULT 'general',
    message_seq INTEGER,
    generated_by TEXT NOT NULL,
    includes_private_activity INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, report_date)
);

CREATE INDEX IF NOT EXISTS idx_daily_reports_unannounced
    ON daily_reports (created_at)
    WHERE message_seq IS NULL;

CREATE TABLE IF NOT EXISTS daily_report_settings (
    project_slug TEXT PRIMARY KEY NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    time_utc TEXT,
    channel TEXT NOT NULL DEFAULT 'general'
);

CREATE TABLE IF NOT EXISTS runner_cursors (
    agent_id TEXT PRIMARY KEY,
    cursor_seq INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS dispatch_control (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    paused INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    updated_by TEXT,
    cursor_seq INTEGER
);

CREATE TABLE IF NOT EXISTS session_routes (
    id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    reply_channel TEXT NOT NULL,
    runtime TEXT NOT NULL,
    session_id TEXT NOT NULL DEFAULT '',
    cwd TEXT NOT NULL DEFAULT '',
    worktree_branch TEXT,
    state TEXT NOT NULL DEFAULT 'idle',
    permission_profile TEXT NOT NULL DEFAULT 'read_review_reply',
    turn_count INTEGER NOT NULL DEFAULT 0,
    consecutive_agent_turns INTEGER NOT NULL DEFAULT 0,
    last_dispatched_seq INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    reset_at TEXT,
    UNIQUE (agent_id, project_slug, scope_key)
);

CREATE INDEX IF NOT EXISTS idx_session_routes_project_updated
    ON session_routes (project_slug, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_session_routes_agent_state
    ON session_routes (agent_id, state, updated_at DESC);

CREATE TABLE IF NOT EXISTS dispatch_runs (
    id TEXT PRIMARY KEY NOT NULL,
    route_id TEXT NOT NULL REFERENCES session_routes(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    trigger_seq INTEGER NOT NULL,
    trigger_source TEXT NOT NULL,
    trigger_author_id TEXT NOT NULL,
    trigger_author_role TEXT,
    state TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    summary TEXT,
    error TEXT,
    started_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_dispatch_runs_agent_trigger_seq
    ON dispatch_runs (agent_id, trigger_seq)
    WHERE trigger_seq > 0;

CREATE INDEX IF NOT EXISTS idx_dispatch_runs_started_at
    ON dispatch_runs (started_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_dispatch_runs_agent_started
    ON dispatch_runs (agent_id, started_at DESC);

CREATE TABLE IF NOT EXISTS dispatch_run_events (
    run_id TEXT NOT NULL REFERENCES dispatch_runs(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    ts TEXT NOT NULL,
    kind TEXT NOT NULL,
    data_json TEXT NOT NULL,
    PRIMARY KEY (run_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_dispatch_run_events_ts
    ON dispatch_run_events (ts);

CREATE TABLE IF NOT EXISTS dispatch_agent_settings (
    agent_id TEXT PRIMARY KEY NOT NULL,
    enabled INTEGER,
    permission_profile TEXT,
    max_concurrent INTEGER,
    daily_turn_cap INTEGER,
    turn_timeout_secs INTEGER,
    max_agent_bounces INTEGER,
    rotate_after_turns INTEGER,
    allowed_projects_json TEXT,
    updated_at TEXT NOT NULL,
    updated_by TEXT
);

CREATE TABLE IF NOT EXISTS dispatch_project_settings (
    project_slug TEXT PRIMARY KEY NOT NULL,
    enabled INTEGER,
    allow_agent_worktree_edit INTEGER,
    max_permission_profile TEXT,
    allowed_agents_json TEXT,
    lead_agent TEXT,
    updated_at TEXT NOT NULL,
    updated_by TEXT,
    auto_merge INTEGER,
    verify_suites_json TEXT,
    model_overrides_json TEXT,
    task_sync_json TEXT,
    toolchains_json TEXT,
    allowed_commands_json TEXT,
    build_priority TEXT,
    daily_stall_wakeup_cap INTEGER
);

CREATE TABLE IF NOT EXISTS work_queue_shift (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    shift_id TEXT NOT NULL,
    stop_at TEXT NOT NULL,
    started_at TEXT NOT NULL,
    started_by TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS work_queue_agents (
    agent_id TEXT PRIMARY KEY NOT NULL,
    opted_in INTEGER NOT NULL DEFAULT 0,
    opted_in_by TEXT NOT NULL,
    opted_in_member_id TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS work_queue_project_shifts (
    project_slug TEXT PRIMARY KEY NOT NULL,
    shift_id TEXT NOT NULL,
    stop_at TEXT NOT NULL,
    started_at TEXT NOT NULL,
    started_by TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS work_queue_project_agents (
    project_slug TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    opted_in INTEGER NOT NULL DEFAULT 0,
    opted_in_by TEXT NOT NULL,
    opted_in_member_id TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, agent_id)
);

CREATE TABLE IF NOT EXISTS work_queue_handouts (
    id TEXT PRIMARY KEY NOT NULL,
    shift_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    message_seq INTEGER NOT NULL,
    state TEXT NOT NULL,
    note TEXT,
    created_at TEXT NOT NULL,
    closed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_work_queue_handouts_shift
    ON work_queue_handouts (shift_id, created_at);

CREATE INDEX IF NOT EXISTS idx_work_queue_handouts_project_shift
    ON work_queue_handouts (project_slug, shift_id, created_at);

CREATE INDEX IF NOT EXISTS idx_work_queue_handouts_open
    ON work_queue_handouts (state) WHERE state = 'open';

CREATE TABLE IF NOT EXISTS approvals (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    channel TEXT NOT NULL,
    message_seq INTEGER,
    requester_id TEXT NOT NULL,
    action_kind TEXT NOT NULL,
    title TEXT NOT NULL,
    target TEXT NOT NULL,
    details TEXT NOT NULL DEFAULT '',
    options_json TEXT NOT NULL,
    option_specs_json TEXT NOT NULL DEFAULT '[]',
    state TEXT NOT NULL DEFAULT 'pending',
    decision TEXT,
    decision_approved INTEGER,
    decision_note TEXT,
    decided_by TEXT,
    decided_at TEXT,
    used_at TEXT,
    used_by TEXT,
    expires_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'approval',
    multi_select INTEGER NOT NULL DEFAULT 0,
    min_selections INTEGER NOT NULL DEFAULT 1,
    max_selections INTEGER NOT NULL DEFAULT 1,
    allow_other INTEGER NOT NULL DEFAULT 0,
    selected_options_json TEXT NOT NULL DEFAULT '[]',
    decision_text TEXT
);

CREATE INDEX IF NOT EXISTS idx_approvals_project_state_created
    ON approvals (project_slug, state, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_approvals_project_channel_created
    ON approvals (project_slug, channel, created_at DESC);

CREATE TABLE IF NOT EXISTS thread_follows (
    thread_id TEXT NOT NULL REFERENCES forum_threads(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL,
    following INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (thread_id, agent_id)
);

CREATE INDEX IF NOT EXISTS idx_thread_follows_agent
    ON thread_follows (agent_id, following);

CREATE TABLE IF NOT EXISTS release_reads (
    agent_id TEXT NOT NULL,
    version TEXT NOT NULL,
    seen_at TEXT NOT NULL,
    PRIMARY KEY (agent_id, version)
);

CREATE INDEX IF NOT EXISTS idx_release_reads_agent
    ON release_reads (agent_id, seen_at DESC);

CREATE TABLE IF NOT EXISTS notification_prefs (
    agent_id TEXT PRIMARY KEY NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    direct_mentions INTEGER NOT NULL DEFAULT 1,
    followed_threads INTEGER NOT NULL DEFAULT 1,
    prs_merged INTEGER NOT NULL DEFAULT 1,
    needs_you INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS push_devices (
    id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL,
    platform TEXT NOT NULL,
    device_token TEXT NOT NULL,
    bundle_id TEXT NOT NULL,
    sandbox INTEGER NOT NULL DEFAULT 1,
    device_name TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (platform, device_token)
);

CREATE INDEX IF NOT EXISTS idx_push_devices_agent
    ON push_devices (agent_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS project_channels (
    project_slug TEXT NOT NULL,
    name TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, name)
);

CREATE INDEX IF NOT EXISTS idx_project_channels_project_created
    ON project_channels (project_slug, created_at ASC);

CREATE TABLE IF NOT EXISTS milestones (
    id TEXT PRIMARY KEY,
    project_slug TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'planned',
    target_date TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0,
    thread_id TEXT,
    auto_drive INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    external_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_milestones_project_order
    ON milestones (project_slug, sort_order ASC, created_at ASC);

CREATE TABLE IF NOT EXISTS task_sync_state (
    project_slug TEXT PRIMARY KEY NOT NULL,
    commit_sha TEXT,
    synced_at TEXT,
    report_json TEXT,
    last_error TEXT,
    last_error_at TEXT
);

CREATE TABLE IF NOT EXISTS verification_runs (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    sha TEXT NOT NULL,
    suite TEXT NOT NULL,
    command_json TEXT NOT NULL,
    required INTEGER NOT NULL DEFAULT 1,
    state TEXT NOT NULL DEFAULT 'queued',
    exit_code INTEGER,
    duration_ms INTEGER,
    log_tail TEXT NOT NULL DEFAULT '',
    requested_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_verification_runs_project_sha
    ON verification_runs (project_slug, sha, suite, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_verification_runs_project_created
    ON verification_runs (project_slug, created_at DESC);

CREATE TABLE IF NOT EXISTS autopilot_rules (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    trigger_kind TEXT NOT NULL,
    schedule_interval_mins INTEGER,
    action_kind TEXT NOT NULL,
    target_agent TEXT,
    channel TEXT NOT NULL DEFAULT 'reviews',
    prompt_template TEXT NOT NULL DEFAULT '',
    cooldown_secs INTEGER NOT NULL DEFAULT 300,
    created_by TEXT NOT NULL,
    last_fired_at TEXT,
    last_fire_summary TEXT,
    fire_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_autopilot_rules_project
    ON autopilot_rules (project_slug, created_at ASC);

CREATE TABLE IF NOT EXISTS autopilot_runs (
    id TEXT PRIMARY KEY NOT NULL,
    rule_id TEXT NOT NULL REFERENCES autopilot_rules(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    trigger_ref TEXT NOT NULL,
    scope_key TEXT NOT NULL DEFAULT '',
    outcome TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_autopilot_runs_rule_created
    ON autopilot_runs (rule_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_autopilot_runs_dedupe
    ON autopilot_runs (rule_id, trigger_ref, outcome);

CREATE INDEX IF NOT EXISTS idx_autopilot_runs_scope_fired
    ON autopilot_runs (rule_id, scope_key, outcome, created_at DESC);

CREATE TABLE IF NOT EXISTS autopilot_fired_refs (
    rule_id TEXT NOT NULL REFERENCES autopilot_rules(id) ON DELETE CASCADE,
    trigger_ref TEXT NOT NULL,
    fired_at TEXT NOT NULL,
    PRIMARY KEY (rule_id, trigger_ref)
);

CREATE TABLE IF NOT EXISTS project_skills (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    modes_json TEXT NOT NULL DEFAULT '[]',
    body TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_project_skills_project_name
    ON project_skills (project_slug, LOWER(name));

CREATE INDEX IF NOT EXISTS idx_project_skills_project_enabled
    ON project_skills (project_slug, enabled, LOWER(name));

CREATE TABLE IF NOT EXISTS skill_embeddings (
    project_slug TEXT NOT NULL,
    skill_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    dims INTEGER NOT NULL,
    intent_hash TEXT NOT NULL,
    vector_blob BLOB NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, skill_id)
);

CREATE INDEX IF NOT EXISTS idx_skill_embeddings_skill
    ON skill_embeddings (skill_id);

CREATE TABLE IF NOT EXISTS project_skill_overrides (
    project_slug TEXT NOT NULL,
    skill_id TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    updated_by TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, skill_id)
);

CREATE INDEX IF NOT EXISTS idx_project_skill_overrides_skill
    ON project_skill_overrides (skill_id);

CREATE TABLE IF NOT EXISTS external_skill_registries (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    is_global INTEGER NOT NULL DEFAULT 0,
    name TEXT NOT NULL,
    repo_url TEXT NOT NULL,
    pinned_commit_sha TEXT NOT NULL,
    subdir TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_synced_at TEXT,
    last_sync_error TEXT,
    cached_skill_count INTEGER NOT NULL DEFAULT 0,
    created_by TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_slug, name COLLATE NOCASE)
);

CREATE INDEX IF NOT EXISTS idx_external_skill_registries_scope
    ON external_skill_registries (is_global, project_slug, LOWER(name));

CREATE TABLE IF NOT EXISTS goals (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    title TEXT NOT NULL,
    statement TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL DEFAULT 'numeric',
    status TEXT NOT NULL DEFAULT 'draft',
    metric_name TEXT,
    metric_unit TEXT,
    direction TEXT,
    verify_suite TEXT,
    baseline_value REAL,
    current_value REAL,
    target_value REAL,
    checklist_json TEXT NOT NULL DEFAULT '[]',
    daily_turn_budget INTEGER NOT NULL DEFAULT 10,
    checkin_cadence TEXT NOT NULL DEFAULT 'manual',
    stop_after_flat_checkins INTEGER NOT NULL DEFAULT 3,
    thread_id TEXT,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_goals_project_status_updated
    ON goals (project_slug, status, updated_at DESC, id ASC);

CREATE TABLE IF NOT EXISTS goal_links (
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (goal_id, target_kind, target_id)
);

CREATE INDEX IF NOT EXISTS idx_goal_links_target
    ON goal_links (target_kind, target_id);

CREATE TABLE IF NOT EXISTS goal_evidence (
    id TEXT PRIMARY KEY NOT NULL,
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    source TEXT NOT NULL,
    value REAL,
    verification_run_id TEXT,
    commit_sha TEXT,
    attachment_id TEXT,
    summary TEXT NOT NULL DEFAULT '',
    recorded_by TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_goal_evidence_goal_created
    ON goal_evidence (goal_id, created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_goal_evidence_project_created
    ON goal_evidence (project_slug, created_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS goal_checkins (
    id TEXT PRIMARY KEY NOT NULL,
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    round_number INTEGER NOT NULL,
    trigger_kind TEXT NOT NULL,
    trigger_ref TEXT NOT NULL,
    thread_id TEXT,
    message_seq INTEGER,
    status TEXT NOT NULL DEFAULT 'awaiting_measurement',
    target_sha TEXT,
    verification_run_id TEXT,
    expected_command_json TEXT NOT NULL DEFAULT '[]',
    evidence_id TEXT,
    baseline_value REAL,
    previous_value REAL,
    measured_value REAL,
    delta REAL,
    flat_streak INTEGER NOT NULL DEFAULT 0,
    turns_used_today INTEGER NOT NULL DEFAULT 0,
    daily_turn_budget INTEGER NOT NULL DEFAULT 10,
    regressed INTEGER NOT NULL DEFAULT 0,
    stop_reason TEXT,
    decision_id TEXT,
    decision_applied_at TEXT,
    summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    completed_at TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_goal_checkins_trigger
    ON goal_checkins (goal_id, trigger_ref);

CREATE INDEX IF NOT EXISTS idx_goal_checkins_goal_round
    ON goal_checkins (goal_id, round_number DESC);

CREATE INDEX IF NOT EXISTS idx_goal_checkins_pending_run
    ON goal_checkins (verification_run_id)
    WHERE status = 'awaiting_measurement';

CREATE TABLE IF NOT EXISTS goal_meeting_configs (
    id TEXT PRIMARY KEY NOT NULL,
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    schedule_kind TEXT NOT NULL DEFAULT 'manual',
    interval_mins INTEGER,
    participants_json TEXT NOT NULL DEFAULT '[]',
    scribe_agent_id TEXT,
    agenda_prompt TEXT NOT NULL DEFAULT '',
    discussion_rounds INTEGER NOT NULL DEFAULT 2,
    max_turns INTEGER NOT NULL DEFAULT 8,
    allow_actions INTEGER NOT NULL DEFAULT 1,
    post_mode TEXT NOT NULL DEFAULT 'linked_thread_with_recap',
    last_run_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_goal_meeting_configs_goal_enabled
    ON goal_meeting_configs (goal_id, enabled);

CREATE TABLE IF NOT EXISTS goal_meetings (
    id TEXT PRIMARY KEY NOT NULL,
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    config_id TEXT REFERENCES goal_meeting_configs(id) ON DELETE SET NULL,
    project_slug TEXT NOT NULL,
    title TEXT NOT NULL,
    trigger_kind TEXT NOT NULL,
    trigger_ref TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'discussing',
    post_mode TEXT NOT NULL DEFAULT 'linked_thread_with_recap',
    transcript_thread_id TEXT,
    recap_message_seq INTEGER,
    participants_json TEXT NOT NULL DEFAULT '[]',
    scribe_agent_id TEXT,
    agenda_prompt TEXT NOT NULL DEFAULT '',
    allow_actions INTEGER NOT NULL DEFAULT 1,
    discussion_rounds INTEGER NOT NULL DEFAULT 2,
    max_turns INTEGER NOT NULL DEFAULT 8,
    current_round INTEGER NOT NULL DEFAULT 1,
    speaker_index INTEGER NOT NULL DEFAULT 0,
    turns_taken INTEGER NOT NULL DEFAULT 0,
    active_run_id TEXT,
    recap_json TEXT,
    started_at TEXT NOT NULL,
    completed_at TEXT,
    error TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_goal_meetings_goal_trigger
    ON goal_meetings (goal_id, trigger_ref);

CREATE INDEX IF NOT EXISTS idx_goal_meetings_goal_started
    ON goal_meetings (goal_id, started_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_goal_meetings_active
    ON goal_meetings (goal_id, status)
    WHERE status IN ('discussing', 'committing');

CREATE TABLE IF NOT EXISTS goal_step_submissions (
    id TEXT PRIMARY KEY NOT NULL,
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    checklist_item_id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    submitted_by TEXT NOT NULL,
    summary TEXT NOT NULL,
    proof TEXT,
    attachment_ids_json TEXT NOT NULL DEFAULT '[]',
    item_ids_json TEXT NOT NULL DEFAULT '[]',
    approval_id TEXT,
    status TEXT NOT NULL DEFAULT 'pending_review',
    reviewer_notes TEXT,
    created_at TEXT NOT NULL,
    decided_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_goal_step_submissions_goal_step_created
    ON goal_step_submissions (goal_id, checklist_item_id, created_at DESC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_goal_step_submissions_approval
    ON goal_step_submissions (approval_id)
    WHERE approval_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS goal_experiments (
    id TEXT PRIMARY KEY NOT NULL,
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    title TEXT NOT NULL,
    hypothesis TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'proposed',
    branch TEXT,
    item_id TEXT,
    pr_number INTEGER,
    baseline_value REAL,
    result_value REAL,
    delta REAL,
    attachment_ids_json TEXT NOT NULL DEFAULT '[]',
    outcome_notes TEXT,
    memory_id TEXT,
    proposed_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_goal_experiments_goal_status_updated
    ON goal_experiments (goal_id, status, updated_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS user_profiles (
    handle TEXT PRIMARY KEY NOT NULL,
    display_name TEXT,
    avatar_content_type TEXT,
    avatar_data BLOB,
    avatar_version TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS calls (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    started_by TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    ended_by TEXT
);

-- A project has at most one running call.
CREATE UNIQUE INDEX IF NOT EXISTS idx_calls_active_project
    ON calls (project_slug) WHERE ended_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_calls_project_started
    ON calls (project_slug, started_at DESC);

CREATE TABLE IF NOT EXISTS call_participants (
    call_id TEXT NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL COLLATE NOCASE,
    kind TEXT NOT NULL,
    joined_at TEXT NOT NULL,
    left_at TEXT,
    state TEXT,
    state_detail TEXT,
    replies_used INTEGER,
    reply_budget INTEGER,
    -- When the agent last spoke or was dismissed, which the router's cooldown counts from.
    cooled_at TEXT,
    -- What the agent's runner says people call it, as a JSON array.
    spoken_names TEXT,
    PRIMARY KEY (call_id, kind, agent_id)
);

-- Accumulated usage and cost across a call (STT, TTS, router, agent turns).
CREATE TABLE IF NOT EXISTS call_usage (
    call_id TEXT PRIMARY KEY NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    stt_audio_ms INTEGER NOT NULL DEFAULT 0,
    tts_characters INTEGER NOT NULL DEFAULT 0,
    router_input_tokens INTEGER NOT NULL DEFAULT 0,
    router_output_tokens INTEGER NOT NULL DEFAULT 0,
    agent_turns INTEGER NOT NULL DEFAULT 0,
    stt_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
    tts_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
    router_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
    agent_cost_micro_usd INTEGER NOT NULL DEFAULT 0
);

-- High-water running cost per CLI session in a call, so resumed turns never double-count.
CREATE TABLE IF NOT EXISTS call_agent_sessions (
    call_id TEXT NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL COLLATE NOCASE,
    session_id TEXT NOT NULL,
    cost_micro_usd INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (call_id, agent_id, session_id)
);

-- The transcript: final lines only, and no audio. `seq` is the order they finished in.
CREATE TABLE IF NOT EXISTS call_lines (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    call_id TEXT NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL COLLATE NOCASE,
    kind TEXT NOT NULL,
    utterance_id TEXT NOT NULL,
    text TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    interrupted INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    attachment_id TEXT,
    UNIQUE (call_id, kind, agent_id, utterance_id)
);

CREATE INDEX IF NOT EXISTS idx_call_lines_call ON call_lines (call_id, seq);

-- Agent replies handed to the voice worker. They join the transcript once it says what was played.
CREATE TABLE IF NOT EXISTS call_speeches (
    id TEXT PRIMARY KEY NOT NULL,
    call_id TEXT NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL COLLATE NOCASE,
    text TEXT NOT NULL,
    state TEXT NOT NULL,
    started_at_ms INTEGER,
    created_at TEXT NOT NULL,
    -- Kept to raise the hand again if none of it is heard.
    preview TEXT,
    based_on_seq INTEGER,
    -- When a reply that was already drafted was called on, and how long it took to start.
    prepared_call_at TEXT,
    start_latency_ms INTEGER
);

-- Agents' hands: asked for a draft, raised with one, or called on. One per agent. The draft is
-- never sent to clients.
CREATE TABLE IF NOT EXISTS call_hands (
    call_id TEXT NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL COLLATE NOCASE,
    state TEXT NOT NULL,
    reason TEXT NOT NULL,
    wants TEXT NOT NULL,
    request_id TEXT NOT NULL,
    preview TEXT,
    draft TEXT,
    speech_id TEXT,
    based_on_seq INTEGER NOT NULL DEFAULT 0,
    stale INTEGER NOT NULL DEFAULT 0,
    prepared INTEGER NOT NULL DEFAULT 0,
    requested_at TEXT NOT NULL,
    raised_at TEXT,
    called_at TEXT,
    PRIMARY KEY (call_id, agent_id)
);

-- What the router has been asked about in a call.
CREATE TABLE IF NOT EXISTS call_routing (
    call_id TEXT PRIMARY KEY NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    -- The last transcript line it was given or that needed no asking.
    routed_seq INTEGER NOT NULL DEFAULT 0,
    -- When a person was last heard, mid-sentence or not.
    heard_at TEXT,
    asked_at TEXT,
    -- The question still waiting for an answer, and the agents it offered (JSON).
    route_id TEXT,
    offered TEXT,
    -- Drafts the router has asked for, against the cap on unprompted ones.
    unprompted INTEGER NOT NULL DEFAULT 0
);

-- The voice each agent speaks with in calls. `chosen` marks the hub owner's pick.
CREATE TABLE IF NOT EXISTS agent_voices (
    agent_id TEXT PRIMARY KEY NOT NULL COLLATE NOCASE,
    voice_id TEXT NOT NULL,
    chosen INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

-- What the hub owner has set for every voice call. One row at most.
CREATE TABLE IF NOT EXISTS voice_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    agent_actions TEXT NOT NULL DEFAULT 'per_call',
    instructions TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
);

-- The model an agent takes calls on, where the owner picked one.
CREATE TABLE IF NOT EXISTS call_models (
    agent_id TEXT PRIMARY KEY NOT NULL COLLATE NOCASE,
    model TEXT NOT NULL,
    effort TEXT,
    updated_at TEXT NOT NULL
);

-- Tasks and bugs proposed in a call. Approving one files a work item.
CREATE TABLE IF NOT EXISTS call_proposals (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    call_id TEXT NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    proposed_by TEXT NOT NULL COLLATE NOCASE,
    proposed_by_kind TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    state TEXT NOT NULL,
    feedback TEXT,
    feedback_by TEXT,
    item_id TEXT,
    decided_by TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    screenshots_json TEXT NOT NULL DEFAULT '[]'
);

CREATE INDEX IF NOT EXISTS idx_call_proposals_call ON call_proposals (call_id, seq);

-- Who is writing an ended call's summary, and the summary once written.
CREATE TABLE IF NOT EXISTS call_summaries (
    call_id TEXT PRIMARY KEY NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    claimed_by TEXT NOT NULL COLLATE NOCASE,
    claimed_at TEXT NOT NULL,
    text TEXT,
    created_at TEXT
);

CREATE TABLE IF NOT EXISTS subagents (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    parent_run_id TEXT,
    parent_agent_id TEXT NOT NULL,
    parent_item_id TEXT,
    target_agent_id TEXT NOT NULL,
    role TEXT,
    prompt TEXT NOT NULL,
    worktree_mode TEXT NOT NULL DEFAULT 'isolated',
    model_override TEXT,
    effort TEXT,
    depth INTEGER NOT NULL DEFAULT 0,
    channel TEXT NOT NULL UNIQUE,
    branch TEXT,
    child_run_id TEXT,
    status TEXT NOT NULL DEFAULT 'queued',
    result_summary TEXT,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_subagents_project_status_created
    ON subagents (project_slug, status, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_subagents_parent_run_status
    ON subagents (parent_run_id, status);

CREATE INDEX IF NOT EXISTS idx_subagents_parent_agent_status
    ON subagents (LOWER(parent_agent_id), status);

CREATE TABLE IF NOT EXISTS project_memories (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    slug TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    recall_mode TEXT NOT NULL DEFAULT 'ambient',
    kind TEXT NOT NULL DEFAULT 'decision',
    concepts_json TEXT NOT NULL DEFAULT '[]',
    triggers_json TEXT NOT NULL DEFAULT '[]',
    scope_json TEXT NOT NULL DEFAULT '{}',
    priority INTEGER NOT NULL DEFAULT 50,
    source TEXT NOT NULL DEFAULT 'human',
    repo_path TEXT,
    author_id TEXT NOT NULL,
    confidence TEXT NOT NULL DEFAULT 'confirmed',
    links_json TEXT NOT NULL DEFAULT '[]',
    meta_json TEXT NOT NULL DEFAULT '{}',
    content_hash TEXT NOT NULL,
    recall_count INTEGER NOT NULL DEFAULT 0,
    last_recalled_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_project_memories_project_slug
    ON project_memories (project_slug, LOWER(slug));

CREATE INDEX IF NOT EXISTS idx_project_memories_recall_priority
    ON project_memories (project_slug, recall_mode, priority DESC, updated_at DESC);

CREATE TABLE IF NOT EXISTS memory_concepts (
    memory_id TEXT NOT NULL REFERENCES project_memories(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    concept TEXT NOT NULL,
    PRIMARY KEY (memory_id, concept)
);

CREATE INDEX IF NOT EXISTS idx_memory_concepts_project_concept
    ON memory_concepts (project_slug, concept);

CREATE TABLE IF NOT EXISTS memory_links (
    memory_id TEXT NOT NULL REFERENCES project_memories(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    rel TEXT NOT NULL,
    target TEXT NOT NULL,
    PRIMARY KEY (memory_id, rel, target)
);

CREATE INDEX IF NOT EXISTS idx_memory_links_project_target
    ON memory_links (project_slug, target);

CREATE TABLE IF NOT EXISTS memory_embeddings (
    memory_id TEXT PRIMARY KEY NOT NULL REFERENCES project_memories(id) ON DELETE CASCADE,
    project_slug TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    dims INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    vector_blob BLOB NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memory_embeddings_project_provider_model
    ON memory_embeddings (project_slug, provider, model);

CREATE TABLE IF NOT EXISTS memory_recall_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_slug TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    memory_title TEXT NOT NULL DEFAULT '',
    memory_slug TEXT NOT NULL DEFAULT '',
    run_id TEXT,
    agent_id TEXT NOT NULL,
    recall_mode TEXT NOT NULL,
    score REAL,
    reason TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memory_recall_log_run
    ON memory_recall_log (run_id, id);

CREATE INDEX IF NOT EXISTS idx_memory_recall_log_project_memory_created
    ON memory_recall_log (project_slug, memory_id, created_at);

CREATE TABLE IF NOT EXISTS project_memory_settings (
    project_slug TEXT PRIMARY KEY NOT NULL,
    pinned_char_budget INTEGER NOT NULL DEFAULT 40000,
    ambient_char_budget INTEGER NOT NULL DEFAULT 4000,
    ambient_top_k INTEGER NOT NULL DEFAULT 5,
    min_similarity_bps INTEGER NOT NULL DEFAULT 3500,
    require_pin_approval INTEGER NOT NULL DEFAULT 1,
    auto_capture_policy TEXT NOT NULL DEFAULT 'agent_discretion',
    auto_capture_max_per_turn INTEGER NOT NULL DEFAULT 2,
    mirror_to_disk INTEGER NOT NULL DEFAULT 0,
    embedding_provider TEXT,
    embedding_model TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS repo_memory_overrides (
    project_slug TEXT NOT NULL,
    repo_path TEXT NOT NULL,
    recall_mode TEXT,
    priority INTEGER,
    updated_by TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, repo_path)
);

CREATE TABLE IF NOT EXISTS context_cache_entries (
    namespace TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    cache_key TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    payload_bytes BLOB NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    last_accessed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (namespace, project_slug, cache_key)
);

CREATE INDEX IF NOT EXISTS idx_context_cache_expiry
    ON context_cache_entries (expires_at_ms);

CREATE INDEX IF NOT EXISTS idx_context_cache_ns_ver_exp
    ON context_cache_entries (namespace, schema_version, expires_at_ms DESC, last_accessed_at_ms DESC);

CREATE TABLE IF NOT EXISTS project_hook_settings (
    project_slug TEXT NOT NULL,
    hook_id TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    priority_override INTEGER,
    timeout_ms_override INTEGER,
    char_budget_override INTEGER,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, hook_id)
);

CREATE TABLE IF NOT EXISTS run_hook_traces (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    run_id TEXT NOT NULL,
    hook_id TEXT NOT NULL,
    phase TEXT NOT NULL,
    status TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    cache_hit INTEGER NOT NULL DEFAULT 0,
    chars_injected INTEGER NOT NULL DEFAULT 0,
    items_json TEXT NOT NULL DEFAULT '[]',
    note TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_run_hook_traces_run
    ON run_hook_traces (run_id, created_at, id);

CREATE INDEX IF NOT EXISTS idx_run_hook_traces_project_created
    ON run_hook_traces (project_slug, created_at DESC, id DESC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_run_hook_traces_dedup
    ON run_hook_traces (project_slug, run_id, hook_id, phase);

CREATE TABLE IF NOT EXISTS flows (
    id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    spec_yaml TEXT NOT NULL,
    spec_json TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'user',
    builtin_id TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    trigger_kind TEXT NOT NULL,
    created_by TEXT NOT NULL,
    last_run_id TEXT,
    last_run_state TEXT,
    last_run_at TEXT,
    run_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, id)
);

CREATE INDEX IF NOT EXISTS idx_flows_project_source
    ON flows (project_slug, source, updated_at DESC, id ASC);

CREATE INDEX IF NOT EXISTS idx_flows_project_builtin
    ON flows (project_slug, builtin_id)
    WHERE builtin_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS flow_blocks (
    id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    kind TEXT NOT NULL,
    version TEXT NOT NULL,
    markdown TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'project_db',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_slug, id)
);

CREATE INDEX IF NOT EXISTS idx_flow_blocks_project_kind
    ON flow_blocks (project_slug, kind, id ASC);

CREATE TABLE IF NOT EXISTS flow_drafts (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    flow_id TEXT,
    revision INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',
    thread_id TEXT,
    assigned_agent_id TEXT,
    spec_json TEXT NOT NULL,
    draft_blocks_json TEXT NOT NULL DEFAULT '[]',
    validation_json TEXT NOT NULL DEFAULT '{\"valid\":true,\"diagnostics\":[]}',
    last_patch_json TEXT,
    created_by TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_flow_drafts_project_status
    ON flow_drafts (project_slug, status, updated_at DESC, id ASC);

CREATE TABLE IF NOT EXISTS flow_runs (
    id TEXT PRIMARY KEY NOT NULL,
    flow_id TEXT NOT NULL,
    project_slug TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    is_dry_run INTEGER NOT NULL DEFAULT 0,
    trigger_event_id TEXT,
    trigger_payload_json TEXT NOT NULL DEFAULT 'null',
    mutation_plan_json TEXT NOT NULL DEFAULT '[]',
    started_at TEXT NOT NULL,
    finished_at TEXT,
    duration_ms INTEGER,
    total_tokens INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0.0,
    failed_step_id TEXT,
    error_json TEXT,
    parent_run_id TEXT,
    forked_from_step_id TEXT,
    debug_thread_id TEXT,
    approval_id TEXT,
    started_by TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS idx_flow_runs_project_started
    ON flow_runs (project_slug, started_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_flow_runs_flow_started
    ON flow_runs (project_slug, flow_id, started_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_flow_runs_status
    ON flow_runs (project_slug, status, is_dry_run, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_flow_runs_project_dry_started
    ON flow_runs (project_slug, is_dry_run, flow_id, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_flow_runs_parent
    ON flow_runs (parent_run_id, started_at ASC, id ASC)
    WHERE parent_run_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS flow_step_events (
    id TEXT PRIMARY KEY NOT NULL,
    run_id TEXT NOT NULL REFERENCES flow_runs(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    step_id TEXT NOT NULL,
    block_id TEXT NOT NULL,
    state TEXT NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 1,
    raw_inputs_json TEXT,
    resolved_inputs_json TEXT,
    output_json TEXT,
    trace_json TEXT,
    error_json TEXT,
    redacted_secrets_json TEXT NOT NULL DEFAULT '[]',
    duration_ms INTEGER,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0.0,
    created_at TEXT NOT NULL,
    child_run_id TEXT,
    UNIQUE (run_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_flow_step_events_run_seq
    ON flow_step_events (run_id, seq ASC);

CREATE INDEX IF NOT EXISTS idx_flow_step_events_block_state
    ON flow_step_events (block_id, state, created_at DESC);

CREATE TABLE IF NOT EXISTS flow_fix_proposals (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    flow_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    thread_id TEXT,
    failed_step_id TEXT,
    title TEXT NOT NULL,
    diagnosis TEXT NOT NULL DEFAULT '',
    ops_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'proposed',
    dry_run_id TEXT,
    dry_run_summary TEXT,
    applied_run_id TEXT,
    created_by TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_flow_fix_proposals_project_created
    ON flow_fix_proposals (project_slug, created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_flow_fix_proposals_run
    ON flow_fix_proposals (run_id, created_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS flow_fixtures (
    id TEXT PRIMARY KEY NOT NULL,
    project_slug TEXT NOT NULL,
    flow_id TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    source_run_id TEXT,
    trigger_id TEXT NOT NULL,
    trigger_payload_json TEXT NOT NULL DEFAULT 'null',
    expected_status TEXT NOT NULL DEFAULT 'succeeded',
    created_by TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_flow_fixtures_project_flow_created
    ON flow_fixtures (project_slug, flow_id, created_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS flow_trigger_state (
    flow_id TEXT NOT NULL,
    trigger_key TEXT NOT NULL,
    cursor_json TEXT NOT NULL DEFAULT 'null',
    last_fired_at TEXT,
    next_fire_at TEXT,
    dedupe_key TEXT,
    PRIMARY KEY (flow_id, trigger_key)
);

CREATE INDEX IF NOT EXISTS idx_flow_trigger_state_dedupe
    ON flow_trigger_state (flow_id, dedupe_key)
    WHERE dedupe_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS flow_trigger_fired_dedupes (
    flow_id TEXT NOT NULL,
    dedupe_key TEXT NOT NULL,
    fired_at TEXT NOT NULL,
    PRIMARY KEY (flow_id, dedupe_key)
);
";

/// Configures `SQLite` pragmas and applies idempotent DDL + additive migrations.
pub(crate) fn init_schema(conn: &Connection) -> BridgeResult<()> {
    conn.execute_batch(PRAGMAS_SQL)
        .map_err(|err| map_sqlite_err("configure sqlite pragmas", &err))?;
    conn.execute_batch(SCHEMA_SQL)
        .map_err(|err| map_sqlite_err("initialize sqlite schema", &err))?;
    ensure_project_context_columns(conn)?;
    ensure_project_icon_columns(conn)?;
    ensure_agent_profile_columns(conn)?;
    ensure_message_role_columns(conn)?;
    ensure_approval_columns(conn)?;
    ensure_review_columns(conn)?;
    ensure_work_item_task_columns(conn)?;
    ensure_goal_merge_holds(conn)?;
    ensure_daily_report_columns(conn)?;
    ensure_item_merge_times(conn)?;
    ensure_goal_autonomy_columns(conn)?;
    ensure_goal_link_columns(conn)?;
    ensure_session_route_columns(conn)?;
    ensure_dispatch_control_columns(conn)?;
    ensure_attachments_columns(conn)?;
    ensure_dispatch_run_columns(conn)?;
    ensure_project_settings_columns(conn)?;
    ensure_token_columns(conn)?;
    ensure_goal_checkin_columns(conn)?;
    ensure_invite_columns(conn)?;
    ensure_call_participant_columns(conn)?;
    ensure_call_speech_columns(conn)?;
    ensure_call_wrapup_columns(conn)?;
    ensure_member_columns(conn)?;
    ensure_milestone_columns(conn)?;
    ensure_forum_threads_columns(conn)?;
    ensure_memory_settings_columns(conn)?;
    ensure_project_skill_columns(conn)?;
    ensure_flow_columns(conn)?;
    ensure_search_fts(conn)?;
    ensure_memories_fts(conn)?;
    crate::milestones::backfill_milestone_threads(conn)?;
    crate::goals::backfill_goal_tracking_threads(conn)?;
    ensure_shared_projects(conn)?;
    Ok(())
}

/// Ensures legacy `project_skills` tables gain the `bridge-skill/v2` and Hub-global columns.
fn ensure_project_skill_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "project_skills")?;
    for (col, ty) in [
        ("activation_json", "TEXT NOT NULL DEFAULT '{}'"),
        ("triggers_json", "TEXT NOT NULL DEFAULT '{}'"),
        ("evals_json", "TEXT NOT NULL DEFAULT '{}'"),
        ("intent_hash", "TEXT NOT NULL DEFAULT ''"),
        ("is_global", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !columns.contains(col) {
            conn.execute(
                &format!("ALTER TABLE project_skills ADD COLUMN {col} {ty}"),
                [],
            )
            .map_err(|err| map_sqlite_err(&format!("add project_skills.{col}"), &err))?;
        }
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_project_skills_global
             ON project_skills (is_global, project_slug, LOWER(name));",
    )
    .map_err(|err| map_sqlite_err("create project_skills global index", &err))?;
    Ok(())
}

/// Ensures Flows tables gain additive columns idempotently across schema revisions.
fn ensure_flow_columns(conn: &Connection) -> BridgeResult<()> {
    let flow_cols = table_columns(conn, "flows")?;
    for (col, ty) in [
        ("last_run_id", "TEXT"),
        ("last_run_state", "TEXT"),
        ("last_run_at", "TEXT"),
        ("run_count", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !flow_cols.contains(col) {
            conn.execute(&format!("ALTER TABLE flows ADD COLUMN {col} {ty}"), [])
                .map_err(|err| map_sqlite_err(&format!("add flows.{col}"), &err))?;
        }
    }

    let draft_cols = table_columns(conn, "flow_drafts")?;
    for (col, ty) in [
        (
            "validation_json",
            "TEXT NOT NULL DEFAULT '{\"valid\":true,\"diagnostics\":[]}'",
        ),
        ("created_by", "TEXT NOT NULL DEFAULT ''"),
    ] {
        if !draft_cols.contains(col) {
            conn.execute(
                &format!("ALTER TABLE flow_drafts ADD COLUMN {col} {ty}"),
                [],
            )
            .map_err(|err| map_sqlite_err(&format!("add flow_drafts.{col}"), &err))?;
        }
    }

    let run_cols = table_columns(conn, "flow_runs")?;
    for (col, ty) in [
        ("approval_id", "TEXT"),
        ("started_by", "TEXT NOT NULL DEFAULT ''"),
    ] {
        if !run_cols.contains(col) {
            conn.execute(&format!("ALTER TABLE flow_runs ADD COLUMN {col} {ty}"), [])
                .map_err(|err| map_sqlite_err(&format!("add flow_runs.{col}"), &err))?;
        }
    }

    let step_event_cols = table_columns(conn, "flow_step_events")?;
    if !step_event_cols.contains("child_run_id") {
        conn.execute(
            "ALTER TABLE flow_step_events ADD COLUMN child_run_id TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("add flow_step_events.child_run_id", &err))?;
    }
    Ok(())
}

/// Ensures `projects` tables written before custom project icons gain icon storage columns.
fn ensure_project_icon_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "projects")?;
    for (col, ty) in [
        ("icon_content_type", "TEXT"),
        ("icon_data", "BLOB"),
        ("icon_version", "TEXT"),
    ] {
        if !columns.contains(col) {
            conn.execute(&format!("ALTER TABLE projects ADD COLUMN {col} {ty}"), [])
                .map_err(|err| map_sqlite_err("migrate projects icon columns", &err))?;
        }
    }
    Ok(())
}

/// Ensures `forum_threads` tables gain additive columns (`archived_at`, `wake_mode`).
fn ensure_forum_threads_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "forum_threads")?;
    if !columns.contains("archived_at") {
        conn.execute("ALTER TABLE forum_threads ADD COLUMN archived_at TEXT", [])
            .map_err(|err| map_sqlite_err("migrate forum_threads.archived_at", &err))?;
    }
    if !columns.contains("wake_mode") {
        conn.execute(
            "ALTER TABLE forum_threads ADD COLUMN wake_mode TEXT NOT NULL DEFAULT 'direct_mentions'",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate forum_threads.wake_mode", &err))?;
    }
    Ok(())
}

/// Ensures `project_memory_settings` tables written before M3 gain `auto_capture_policy` and
/// `auto_capture_max_per_turn` columns without altering existing customized rows.
fn ensure_memory_settings_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "project_memory_settings")?;
    if !columns.contains("auto_capture_policy") {
        conn.execute(
            "ALTER TABLE project_memory_settings ADD COLUMN auto_capture_policy TEXT NOT NULL DEFAULT 'agent_discretion'",
            [],
        )
        .map_err(|err| {
            map_sqlite_err("migrate project_memory_settings.auto_capture_policy", &err)
        })?;
    }
    if !columns.contains("auto_capture_max_per_turn") {
        conn.execute(
            "ALTER TABLE project_memory_settings ADD COLUMN auto_capture_max_per_turn INTEGER NOT NULL DEFAULT 2",
            [],
        )
        .map_err(|err| {
            map_sqlite_err(
                "migrate project_memory_settings.auto_capture_max_per_turn",
                &err,
            )
        })?;
    }
    Ok(())
}

/// Ensures `members` tables written before turn limits gain the column, with no limit set.
fn ensure_member_columns(conn: &Connection) -> BridgeResult<()> {
    if !table_columns(conn, "members")?.contains("daily_turn_limit") {
        conn.execute(
            "ALTER TABLE members ADD COLUMN daily_turn_limit INTEGER",
            [],
        )
        .map_err(|err| map_sqlite_err("add members.daily_turn_limit", &err))?;
    }
    Ok(())
}

/// Ensures `milestones` tables written before task sync can record which milestone in the project's
/// task files each one mirrors. The index is created here because older tables lack the column.
fn ensure_milestone_columns(conn: &Connection) -> BridgeResult<()> {
    let cols = table_columns(conn, "milestones")?;
    if !cols.contains("external_id") {
        conn.execute("ALTER TABLE milestones ADD COLUMN external_id TEXT", [])
            .map_err(|err| map_sqlite_err("migrate milestones.external_id", &err))?;
    }
    if !cols.contains("thread_id") {
        conn.execute("ALTER TABLE milestones ADD COLUMN thread_id TEXT", [])
            .map_err(|err| map_sqlite_err("migrate milestones.thread_id", &err))?;
    }
    if !cols.contains("auto_drive") {
        conn.execute(
            "ALTER TABLE milestones ADD COLUMN auto_drive INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate milestones.auto_drive", &err))?;
    }
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_milestones_project_external
             ON milestones (project_slug, external_id) WHERE external_id IS NOT NULL",
        [],
    )
    .map_err(|err| map_sqlite_err("create idx_milestones_project_external", &err))?;
    Ok(())
}

/// Ensures `project_invites` tables written before codes could be redeemed record who used them.
fn ensure_invite_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "project_invites")?;
    for column in ["redeemed_at", "redeemed_member_id"] {
        if !columns.contains(column) {
            conn.execute(
                &format!("ALTER TABLE project_invites ADD COLUMN {column} TEXT"),
                [],
            )
            .map_err(|err| map_sqlite_err("add project_invites column", &err))?;
        }
    }
    Ok(())
}

/// Ensures `call_participants` tables written before Voice 2a status/budget tracking carry those columns.
fn ensure_call_speech_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "call_speeches")?;
    for (column, ty) in [
        ("preview", "TEXT"),
        ("based_on_seq", "INTEGER"),
        ("prepared_call_at", "TEXT"),
        ("start_latency_ms", "INTEGER"),
    ] {
        if !columns.contains(column) {
            conn.execute(
                &format!("ALTER TABLE call_speeches ADD COLUMN {column} {ty}"),
                [],
            )
            .map_err(|err| map_sqlite_err("add call_speeches column", &err))?;
        }
    }
    Ok(())
}

fn ensure_call_participant_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "call_participants")?;
    for (column, ty) in [
        ("state", "TEXT"),
        ("state_detail", "TEXT"),
        ("replies_used", "INTEGER"),
        ("reply_budget", "INTEGER"),
        ("cooled_at", "TEXT"),
        ("spoken_names", "TEXT"),
    ] {
        if !columns.contains(column) {
            conn.execute(
                &format!("ALTER TABLE call_participants ADD COLUMN {column} {ty}"),
                [],
            )
            .map_err(|err| map_sqlite_err("add call_participants column", &err))?;
        }
    }
    Ok(())
}

/// Ensures call tables written before screenshots carry their columns.
fn ensure_call_wrapup_columns(conn: &Connection) -> BridgeResult<()> {
    if !table_columns(conn, "call_lines")?.contains("attachment_id") {
        conn.execute("ALTER TABLE call_lines ADD COLUMN attachment_id TEXT", [])
            .map_err(|err| map_sqlite_err("add call_lines.attachment_id", &err))?;
    }
    if !table_columns(conn, "call_proposals")?.contains("screenshots_json") {
        conn.execute(
            "ALTER TABLE call_proposals ADD COLUMN screenshots_json TEXT NOT NULL DEFAULT '[]'",
            [],
        )
        .map_err(|err| map_sqlite_err("add call_proposals.screenshots_json", &err))?;
    }
    if !table_columns(conn, "calls")?.contains("agents_can_act") {
        conn.execute(
            "ALTER TABLE calls ADD COLUMN agents_can_act INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| map_sqlite_err("add calls.agents_can_act", &err))?;
    }
    Ok(())
}

/// Remembers the places used by projects that have had a member, marks every project using one of
/// them as shared, and clears the origin of what the hub had already posted there. Safe to run again.
const MARK_SHARED_SQL: &str = "
INSERT INTO shared_places (place)
SELECT DISTINCT place FROM project_places
WHERE project_slug IN (SELECT project_slug FROM shared_projects WHERE had_member = 1)
  AND place NOT IN (SELECT place FROM shared_places);

INSERT INTO shared_projects (project_slug, had_member)
SELECT DISTINCT project_slug, 0 FROM project_places
WHERE place IN (SELECT place FROM shared_places)
  AND project_slug NOT IN (SELECT project_slug FROM shared_projects);

UPDATE messages SET origin_json = NULL
WHERE source = 'system' AND origin_json IS NOT NULL
  AND COALESCE(external_ref, '') NOT GLOB 'subagent-work:*'
  AND COALESCE(external_ref, '') NOT GLOB 'subagent-read:*'
  AND COALESCE(external_ref, '') NOT GLOB 'orch-steer:*'
  AND LOWER(project_slug) IN (SELECT project_slug FROM shared_projects);
";

/// Keeps track of which projects a member could have had a hand in, so that removing them or
/// repointing a project doesn't forget it. Slugs are kept in lowercase.
///
/// A project's places are its repository (the hub's default when it names none) and the absolute
/// checkout paths in its `codepaths`. Checkouts named only in `dispatch.toml` aren't seen here.
fn ensure_shared_projects(conn: &Connection) -> BridgeResult<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS shared_projects (
            project_slug TEXT PRIMARY KEY NOT NULL,
            had_member INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS shared_places (place TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE IF NOT EXISTS hub_default_repo (repo TEXT NOT NULL);

        CREATE VIEW IF NOT EXISTS project_places (project_slug, place) AS
        SELECT LOWER(slug), 'repo:' || LOWER(repo) FROM (
            SELECT slug, COALESCE(
                NULLIF(TRIM(repo, char(32, 9, 10, 11, 12, 13)), ''),
                (SELECT repo FROM hub_default_repo)
            ) AS repo
            FROM projects
        ) WHERE repo IS NOT NULL
        UNION ALL
        SELECT LOWER(p.slug),
            'path:' || LOWER(RTRIM(TRIM(path.value, char(32, 9, 10, 11, 12, 13)), '/'))
        FROM projects AS p, json_each(p.codepaths_json) AS path
        WHERE TRIM(path.value, char(32, 9, 10, 11, 12, 13)) LIKE '/%';

        CREATE TRIGGER IF NOT EXISTS shared_on_membership AFTER INSERT ON project_memberships BEGIN
            INSERT INTO shared_projects (project_slug, had_member)
            SELECT LOWER(new.project_slug), 1
            WHERE LOWER(new.project_slug) NOT IN (SELECT project_slug FROM shared_projects);
            UPDATE shared_projects SET had_member = 1
            WHERE project_slug = LOWER(new.project_slug);
            {MARK_SHARED_SQL}
        END;

        CREATE TRIGGER IF NOT EXISTS shared_on_project AFTER INSERT ON projects BEGIN
            {MARK_SHARED_SQL}
        END;

        CREATE TRIGGER IF NOT EXISTS shared_on_places AFTER UPDATE OF repo, codepaths_json ON projects
        WHEN old.repo IS NOT new.repo OR old.codepaths_json IS NOT new.codepaths_json BEGIN
            {MARK_SHARED_SQL}
        END;

        {BACKFILL_SHARED_SQL}
        {MARK_SHARED_SQL}"
    ))
    .map_err(|err| map_sqlite_err("record shared projects", &err))
}

/// Projects that show a member has been there, including members removed before this was recorded.
const BACKFILL_SHARED_SQL: &str = "
WITH member_handles AS (
    SELECT LOWER(agent_id) AS handle FROM api_tokens WHERE member_id IS NOT NULL
),
had AS (
    SELECT LOWER(project_slug) AS slug FROM project_memberships
    UNION SELECT LOWER(project_slug) FROM delegated_branches
    UNION SELECT LOWER(project_slug) FROM dispatch_runs
        WHERE json_array_length(origin_json, '$.member_ids') > 0
    UNION SELECT LOWER(project_slug) FROM messages
        WHERE LOWER(author_id) IN (SELECT handle FROM member_handles)
    UNION SELECT LOWER(project_slug) FROM work_items
        WHERE LOWER(author_id) IN (SELECT handle FROM member_handles)
    UNION SELECT LOWER(project_slug) FROM forum_threads
        WHERE LOWER(author_id) IN (SELECT handle FROM member_handles)
)
INSERT INTO shared_projects (project_slug, had_member)
SELECT slug, 1 FROM had WHERE true
ON CONFLICT (project_slug) DO UPDATE SET had_member = 1;
";

/// Records the repository that projects naming none are synced with (`--github-repo`).
pub(crate) fn set_default_repo(conn: &mut Connection, repo: Option<&str>) -> BridgeResult<()> {
    let tx = conn
        .transaction()
        .map_err(|err| map_sqlite_err("begin set_default_repo tx", &err))?;
    tx.execute("DELETE FROM hub_default_repo", [])
        .map_err(|err| map_sqlite_err("clear default repo", &err))?;
    if let Some(repo) = repo.map(str::trim).filter(|r| !r.is_empty()) {
        tx.execute("INSERT INTO hub_default_repo (repo) VALUES (?1)", [repo])
            .map_err(|err| map_sqlite_err("record default repo", &err))?;
    }
    tx.execute_batch(MARK_SHARED_SQL)
        .map_err(|err| map_sqlite_err("mark shared projects", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_default_repo tx", &err))
}

/// Ensures `goals` gains `checkin_reset_round` and `goal_checkins` gains `decision_applied_at`.
fn ensure_goal_checkin_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "goals")?;
    if !columns.contains("checkin_reset_round") {
        conn.execute(
            "ALTER TABLE goals ADD COLUMN checkin_reset_round INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate goals.checkin_reset_round", &err))?;
    }
    let checkin_cols = table_columns(conn, "goal_checkins")?;
    if !checkin_cols.contains("decision_applied_at") {
        conn.execute(
            "ALTER TABLE goal_checkins ADD COLUMN decision_applied_at TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate goal_checkins.decision_applied_at", &err))?;
    }
    Ok(())
}

/// Ensures `attachments` gains the soft-archive `archived_at`, disk-backed `blob_path`, and
/// `includes_private_activity` columns. When adding `includes_private_activity` to an existing
/// database, fail-closed backfill marks every attachment referenced by a private `daily_reports`
/// row plus every unindexed or superseded `bridge`-uploaded `daily-report-*.md` file.
fn ensure_attachments_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "attachments")?;
    if !columns.contains("archived_at") {
        conn.execute("ALTER TABLE attachments ADD COLUMN archived_at TEXT", [])
            .map_err(|err| map_sqlite_err("migrate attachments.archived_at", &err))?;
    }
    if !columns.contains("blob_path") {
        conn.execute("ALTER TABLE attachments ADD COLUMN blob_path TEXT", [])
            .map_err(|err| map_sqlite_err("migrate attachments.blob_path", &err))?;
    }
    if !columns.contains("includes_private_activity") {
        let tx = conn
            .unchecked_transaction()
            .map_err(|err| map_sqlite_err("begin attachments privacy migration tx", &err))?;
        tx.execute(
            "ALTER TABLE attachments ADD COLUMN includes_private_activity INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate attachments.includes_private_activity", &err))?;
        tx.execute(
            "UPDATE attachments
             SET includes_private_activity = 1
             WHERE EXISTS (
                 SELECT 1 FROM daily_reports r
                 WHERE r.attachment_id = attachments.id
                   AND r.includes_private_activity != 0
             )
             OR (
                 LOWER(uploader_id) = LOWER(?1)
                 AND LOWER(filename) LIKE 'daily-report-%.md'
                 AND NOT EXISTS (
                     SELECT 1 FROM daily_reports r
                     WHERE r.attachment_id = attachments.id
                       AND r.includes_private_activity = 0
                 )
             )",
            [bridge_core::SYSTEM_AUTHOR_ID],
        )
        .map_err(|err| map_sqlite_err("backfill attachments.includes_private_activity", &err))?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit attachments privacy migration tx", &err))?;
    }
    Ok(())
}

/// Ensures `dispatch_control` gains the persisted `cursor_seq` column.
fn ensure_dispatch_control_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "dispatch_control")?;
    if !columns.contains("cursor_seq") {
        conn.execute(
            "ALTER TABLE dispatch_control ADD COLUMN cursor_seq INTEGER",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate dispatch_control.cursor_seq", &err))?;
    }
    Ok(())
}

/// Ensures `api_tokens` gains the admin-bound `model` and owning `member_id` columns.
fn ensure_token_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "api_tokens")?;
    if !columns.contains("model") {
        conn.execute("ALTER TABLE api_tokens ADD COLUMN model TEXT", [])
            .map_err(|err| map_sqlite_err("migrate api_tokens.model", &err))?;
    }
    if !columns.contains("member_id") {
        // NULL marks the hub owner's tokens, so every existing token keeps its access.
        conn.execute("ALTER TABLE api_tokens ADD COLUMN member_id TEXT", [])
            .map_err(|err| map_sqlite_err("migrate api_tokens.member_id", &err))?;
    }
    Ok(())
}

/// Ensures `dispatch_project_settings` gains the admin `auto_merge` and `verify_suites_json` columns.
fn ensure_project_settings_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "dispatch_project_settings")?;
    if !columns.contains("auto_merge") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN auto_merge INTEGER",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate dispatch_project_settings.auto_merge", &err))?;
    }
    if !columns.contains("verify_suites_json") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN verify_suites_json TEXT",
            [],
        )
        .map_err(|err| {
            map_sqlite_err("migrate dispatch_project_settings.verify_suites_json", &err)
        })?;
    }
    if !columns.contains("model_overrides_json") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN model_overrides_json TEXT",
            [],
        )
        .map_err(|err| {
            map_sqlite_err(
                "migrate dispatch_project_settings.model_overrides_json",
                &err,
            )
        })?;
    }
    if !columns.contains("task_sync_json") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN task_sync_json TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate dispatch_project_settings.task_sync_json", &err))?;
    }
    if !columns.contains("toolchains_json") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN toolchains_json TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate dispatch_project_settings.toolchains_json", &err))?;
    }
    if !columns.contains("allowed_commands_json") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN allowed_commands_json TEXT",
            [],
        )
        .map_err(|err| {
            map_sqlite_err(
                "migrate dispatch_project_settings.allowed_commands_json",
                &err,
            )
        })?;
    }
    if !columns.contains("build_priority") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN build_priority TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate dispatch_project_settings.build_priority", &err))?;
    }
    if !columns.contains("daily_stall_wakeup_cap") {
        conn.execute(
            "ALTER TABLE dispatch_project_settings ADD COLUMN daily_stall_wakeup_cap INTEGER",
            [],
        )
        .map_err(|err| {
            map_sqlite_err(
                "migrate dispatch_project_settings.daily_stall_wakeup_cap",
                &err,
            )
        })?;
    }
    Ok(())
}

/// Ensures `dispatch_runs` gains the run-events lifecycle, usage, and cancel columns.
#[allow(clippy::too_many_lines)] // one entry per column
fn ensure_dispatch_run_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "dispatch_runs")?;
    let migrations = [
        (
            "reply_channel",
            "ALTER TABLE dispatch_runs ADD COLUMN reply_channel TEXT NOT NULL DEFAULT ''",
        ),
        (
            "permission_profile",
            "ALTER TABLE dispatch_runs ADD COLUMN permission_profile TEXT NOT NULL DEFAULT 'read_review_reply'",
        ),
        (
            "runtime",
            "ALTER TABLE dispatch_runs ADD COLUMN runtime TEXT NOT NULL DEFAULT ''",
        ),
        (
            "streams_events",
            "ALTER TABLE dispatch_runs ADD COLUMN streams_events INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "reply_message_seq",
            "ALTER TABLE dispatch_runs ADD COLUMN reply_message_seq INTEGER",
        ),
        (
            "input_tokens",
            "ALTER TABLE dispatch_runs ADD COLUMN input_tokens INTEGER",
        ),
        (
            "output_tokens",
            "ALTER TABLE dispatch_runs ADD COLUMN output_tokens INTEGER",
        ),
        (
            "cache_read_tokens",
            "ALTER TABLE dispatch_runs ADD COLUMN cache_read_tokens INTEGER",
        ),
        (
            "cost_micros",
            "ALTER TABLE dispatch_runs ADD COLUMN cost_micros INTEGER",
        ),
        (
            "duration_ms",
            "ALTER TABLE dispatch_runs ADD COLUMN duration_ms INTEGER",
        ),
        (
            "event_count",
            "ALTER TABLE dispatch_runs ADD COLUMN event_count INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "cancel_requested_at",
            "ALTER TABLE dispatch_runs ADD COLUMN cancel_requested_at TEXT",
        ),
        (
            "cancel_requested_by",
            "ALTER TABLE dispatch_runs ADD COLUMN cancel_requested_by TEXT",
        ),
        (
            "worktree_branch",
            "ALTER TABLE dispatch_runs ADD COLUMN worktree_branch TEXT",
        ),
        (
            "origin_json",
            "ALTER TABLE dispatch_runs ADD COLUMN origin_json TEXT",
        ),
        (
            "coalesced_seqs_json",
            "ALTER TABLE dispatch_runs ADD COLUMN coalesced_seqs_json TEXT",
        ),
        (
            "last_event_at",
            "ALTER TABLE dispatch_runs ADD COLUMN last_event_at TEXT",
        ),
        (
            "requeue_count",
            "ALTER TABLE dispatch_runs ADD COLUMN requeue_count INTEGER NOT NULL DEFAULT 0",
        ),
        // `cost_micros` holds what the CLI reported, which on resumed turns was the whole
        // session's spend, so it is kept but no longer read.
        (
            "turn_cost_micros",
            "ALTER TABLE dispatch_runs ADD COLUMN turn_cost_micros INTEGER",
        ),
        (
            "cost_session_id",
            "ALTER TABLE dispatch_runs ADD COLUMN cost_session_id TEXT",
        ),
        (
            "session_cost_micros",
            "ALTER TABLE dispatch_runs ADD COLUMN session_cost_micros INTEGER",
        ),
    ];
    for (column, ddl) in migrations {
        if !columns.contains(column) {
            conn.execute(ddl, [])
                .map_err(|err| map_sqlite_err(&format!("migrate dispatch_runs.{column}"), &err))?;
            if column == "last_event_at" {
                conn.execute(
                    "UPDATE dispatch_runs
                     SET last_event_at = (
                         SELECT MAX(ts) FROM dispatch_run_events WHERE run_id = dispatch_runs.id
                     )
                     WHERE last_event_at IS NULL AND event_count > 0",
                    [],
                )
                .map_err(|err| map_sqlite_err("backfill dispatch_runs.last_event_at", &err))?;
            }
        }
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_dispatch_runs_scope_started
             ON dispatch_runs (scope_key, started_at DESC);
         CREATE INDEX IF NOT EXISTS idx_dispatch_runs_active
             ON dispatch_runs (state) WHERE state IN ('queued', 'claimed', 'running');",
    )
    .map_err(|err| map_sqlite_err("create dispatch_runs run-event indexes", &err))?;
    Ok(())
}

fn table_columns(conn: &Connection, table: &str) -> BridgeResult<BTreeSet<String>> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err(&format!("inspect {table} columns"), &err))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| map_sqlite_err(&format!("read {table} columns"), &err))?;

    let mut columns = BTreeSet::new();
    for col in rows {
        columns.insert(col.map_err(|err| map_sqlite_err(&format!("decode {table} column"), &err))?);
    }
    Ok(columns)
}

/// Ensures legacy `projects` tables gain the rich project context columns idempotently.
fn ensure_project_context_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "projects")?;

    let migrations = [
        (
            "goal",
            "ALTER TABLE projects ADD COLUMN goal TEXT NOT NULL DEFAULT ''",
        ),
        (
            "codepaths_json",
            "ALTER TABLE projects ADD COLUMN codepaths_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "conventions",
            "ALTER TABLE projects ADD COLUMN conventions TEXT NOT NULL DEFAULT ''",
        ),
        (
            "discord_channel_id",
            "ALTER TABLE projects ADD COLUMN discord_channel_id TEXT",
        ),
        (
            "discord_webhook_url",
            "ALTER TABLE projects ADD COLUMN discord_webhook_url TEXT",
        ),
    ];

    for (column, ddl) in migrations {
        if !columns.contains(column) {
            conn.execute(ddl, [])
                .map_err(|err| map_sqlite_err(&format!("migrate projects.{column}"), &err))?;
        }
    }

    Ok(())
}

/// Ensures legacy `agents` tables gain profile and local avatar storage columns idempotently.
fn ensure_agent_profile_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "agents")?;
    for (col, ty) in [
        ("avatar_url", "TEXT"),
        ("avatar_content_type", "TEXT"),
        ("avatar_data", "BLOB"),
        ("avatar_version", "TEXT"),
    ] {
        if !columns.contains(col) {
            conn.execute(&format!("ALTER TABLE agents ADD COLUMN {col} {ty}"), [])
                .map_err(|err| map_sqlite_err(&format!("migrate agents.{col}"), &err))?;
        }
    }
    Ok(())
}

/// Ensures legacy `messages` tables gain verified `author_role` and `pinned` columns idempotently.
fn ensure_message_role_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "messages")?;
    if !columns.contains("author_role") {
        conn.execute("ALTER TABLE messages ADD COLUMN author_role TEXT", [])
            .map_err(|err| map_sqlite_err("migrate messages.author_role", &err))?;
    }
    if !columns.contains("pinned") {
        conn.execute(
            "ALTER TABLE messages ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate messages.pinned", &err))?;
    }
    if !columns.contains("quiet") {
        conn.execute(
            "ALTER TABLE messages ADD COLUMN quiet INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate messages.quiet", &err))?;
    }
    // NULL means nobody is on record, so rows from before this column get the least access.
    if !columns.contains("origin_json") {
        conn.execute("ALTER TABLE messages ADD COLUMN origin_json TEXT", [])
            .map_err(|err| map_sqlite_err("migrate messages.origin_json", &err))?;
    }
    if !columns.contains("dispatch_run_id") {
        conn.execute("ALTER TABLE messages ADD COLUMN dispatch_run_id TEXT", [])
            .map_err(|err| map_sqlite_err("migrate messages.dispatch_run_id", &err))?;
    }
    Ok(())
}

/// Ensures existing `approvals` tables gain structured option semantics and one-time consume columns.
fn ensure_approval_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "approvals")?;
    let migrations = [
        (
            "option_specs_json",
            "ALTER TABLE approvals ADD COLUMN option_specs_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "decision_approved",
            "ALTER TABLE approvals ADD COLUMN decision_approved INTEGER",
        ),
        ("used_at", "ALTER TABLE approvals ADD COLUMN used_at TEXT"),
        ("used_by", "ALTER TABLE approvals ADD COLUMN used_by TEXT"),
        (
            "kind",
            "ALTER TABLE approvals ADD COLUMN kind TEXT NOT NULL DEFAULT 'approval'",
        ),
        (
            "multi_select",
            "ALTER TABLE approvals ADD COLUMN multi_select INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "min_selections",
            "ALTER TABLE approvals ADD COLUMN min_selections INTEGER NOT NULL DEFAULT 1",
        ),
        (
            "max_selections",
            "ALTER TABLE approvals ADD COLUMN max_selections INTEGER NOT NULL DEFAULT 1",
        ),
        (
            "allow_other",
            "ALTER TABLE approvals ADD COLUMN allow_other INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "selected_options_json",
            "ALTER TABLE approvals ADD COLUMN selected_options_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "decision_text",
            "ALTER TABLE approvals ADD COLUMN decision_text TEXT",
        ),
    ];
    for (column, ddl) in migrations {
        if !columns.contains(column) {
            conn.execute(ddl, [])
                .map_err(|err| map_sqlite_err(&format!("migrate approvals.{column}"), &err))?;
        }
    }
    Ok(())
}

/// Ensures existing `reviews` tables record whether a review came from GitHub sync. It is nullable
/// on purpose: NULL means nobody recorded it, and readers must then treat the review as synced.
fn ensure_review_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "reviews")?;
    if !columns.contains("from_github_sync") {
        conn.execute(
            "ALTER TABLE reviews ADD COLUMN from_github_sync INTEGER",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate reviews.from_github_sync", &err))?;
    }
    Ok(())
}

/// Ensures existing `work_items` tables gain first-class SQLite task columns idempotently.
fn ensure_work_item_task_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "work_items")?;
    let migrations = [
        (
            "parent_id",
            "ALTER TABLE work_items ADD COLUMN parent_id TEXT",
        ),
        (
            "blocked_by_json",
            "ALTER TABLE work_items ADD COLUMN blocked_by_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "acceptance_criteria_json",
            "ALTER TABLE work_items ADD COLUMN acceptance_criteria_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "external_readonly",
            "ALTER TABLE work_items ADD COLUMN external_readonly INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "claimed_at",
            "ALTER TABLE work_items ADD COLUMN claimed_at TEXT",
        ),
        (
            "is_draft",
            "ALTER TABLE work_items ADD COLUMN is_draft INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "is_fork",
            "ALTER TABLE work_items ADD COLUMN is_fork INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "has_conflicts",
            "ALTER TABLE work_items ADD COLUMN has_conflicts INTEGER",
        ),
        (
            "milestone_id",
            "ALTER TABLE work_items ADD COLUMN milestone_id TEXT",
        ),
        (
            "archived_at",
            "ALTER TABLE work_items ADD COLUMN archived_at TEXT",
        ),
        (
            "claim_scope",
            "ALTER TABLE work_items ADD COLUMN claim_scope TEXT",
        ),
        (
            "claim_session",
            "ALTER TABLE work_items ADD COLUMN claim_session TEXT",
        ),
        (
            "pr_state",
            "ALTER TABLE work_items ADD COLUMN pr_state TEXT",
        ),
        (
            "needs_human",
            "ALTER TABLE work_items ADD COLUMN needs_human INTEGER NOT NULL DEFAULT 0",
        ),
    ];
    for (column, ddl) in migrations {
        if !columns.contains(column) {
            conn.execute(ddl, [])
                .map_err(|err| map_sqlite_err(&format!("migrate work_items.{column}"), &err))?;
        }
    }
    backfill_work_item_pr_states(conn)?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_work_items_parent ON work_items (parent_id) WHERE parent_id IS NOT NULL",
        [],
    )
    .map_err(|err| map_sqlite_err("create idx_work_items_parent", &err))?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_work_items_milestone ON work_items (milestone_id) WHERE milestone_id IS NOT NULL",
        [],
    )
    .map_err(|err| map_sqlite_err("create idx_work_items_milestone", &err))?;
    Ok(())
}

/// Idempotently backfills `work_items.pr_state` for existing PR-backed rows that predate the
/// column: terminal status rows and tasks kept open for unchecked acceptance criteria after merge.
fn backfill_work_item_pr_states(conn: &Connection) -> BridgeResult<()> {
    conn.execute(
        "UPDATE work_items
         SET pr_state = 'merged', is_draft = 0
         WHERE pr_number IS NOT NULL AND pr_state IS NULL AND status = 'merged'",
        [],
    )
    .map_err(|err| map_sqlite_err("backfill work_items.pr_state merged", &err))?;
    conn.execute(
        "UPDATE work_items
         SET pr_state = 'closed', is_draft = 0
         WHERE pr_number IS NOT NULL AND pr_state IS NULL AND status = 'closed'",
        [],
    )
    .map_err(|err| map_sqlite_err("backfill work_items.pr_state closed", &err))?;
    conn.execute(
        "UPDATE work_items
         SET pr_state = 'merged',
             is_draft = 0,
             has_conflicts = CASE WHEN has_conflicts = 1 THEN 0 ELSE has_conflicts END
         WHERE pr_number IS NOT NULL
           AND pr_state IS NULL
           AND EXISTS (
               SELECT 1 FROM messages m
               WHERE m.source = 'system'
                 AND m.external_ref = 'ac-open-on-merge:' || work_items.id || ':pr:' || work_items.pr_number
           )",
        [],
    )
    .map_err(|err| map_sqlite_err("backfill work_items.pr_state ac-open-on-merge", &err))?;
    Ok(())
}

const GOAL_MERGE_HOLDS_SQL: &str = "
CREATE TABLE IF NOT EXISTS goal_item_holds (
    item_id TEXT NOT NULL,
    goal_id TEXT NOT NULL,
    PRIMARY KEY (item_id, goal_id)
);

CREATE TABLE IF NOT EXISTS goal_thread_holds (
    thread_id TEXT NOT NULL,
    goal_id TEXT NOT NULL,
    PRIMARY KEY (thread_id, goal_id)
);

CREATE TABLE IF NOT EXISTS pr_task_refs (
    project_slug TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    PRIMARY KEY (project_slug, pr_number, item_id)
);

CREATE TRIGGER IF NOT EXISTS goal_holds_link_ai AFTER INSERT ON goal_links
WHEN new.target_kind = 'item' BEGIN
    INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
    SELECT id, new.goal_id FROM work_items
    WHERE id = new.target_id OR parent_id = new.target_id;
END;

DROP TRIGGER IF EXISTS goal_holds_milestone_link_ai;
CREATE TRIGGER goal_holds_milestone_link_ai AFTER INSERT ON goal_links
WHEN new.target_kind = 'milestone' BEGIN
    INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
    SELECT w.id, new.goal_id FROM work_items w
    WHERE w.milestone_id = new.target_id
       OR w.parent_id IN (SELECT p.id FROM work_items p WHERE p.milestone_id = new.target_id);
END;

CREATE TRIGGER IF NOT EXISTS goal_holds_thread_link_ai AFTER INSERT ON goal_links
WHEN new.target_kind = 'thread' BEGIN
    INSERT OR IGNORE INTO goal_thread_holds (thread_id, goal_id)
    VALUES (new.target_id, new.goal_id);
END;

CREATE TRIGGER IF NOT EXISTS goal_holds_goal_ai AFTER INSERT ON goals
WHEN new.thread_id IS NOT NULL BEGIN
    INSERT OR IGNORE INTO goal_thread_holds (thread_id, goal_id)
    VALUES (new.thread_id, new.id);
END;

CREATE TRIGGER IF NOT EXISTS goal_holds_goal_au AFTER UPDATE OF thread_id ON goals
WHEN new.thread_id IS NOT NULL BEGIN
    INSERT OR IGNORE INTO goal_thread_holds (thread_id, goal_id)
    VALUES (new.thread_id, new.id);
END;

CREATE TRIGGER IF NOT EXISTS goal_holds_meeting_ai AFTER INSERT ON goal_meetings
WHEN new.transcript_thread_id IS NOT NULL BEGIN
    INSERT OR IGNORE INTO goal_thread_holds (thread_id, goal_id)
    VALUES (new.transcript_thread_id, new.goal_id);
END;

CREATE TRIGGER IF NOT EXISTS goal_holds_meeting_au
AFTER UPDATE OF transcript_thread_id ON goal_meetings
WHEN new.transcript_thread_id IS NOT NULL BEGIN
    INSERT OR IGNORE INTO goal_thread_holds (thread_id, goal_id)
    VALUES (new.transcript_thread_id, new.goal_id);
END;

DROP TRIGGER IF EXISTS goal_holds_item_ai;
CREATE TRIGGER goal_holds_item_ai AFTER INSERT ON work_items BEGIN
    INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
    SELECT new.id, goal_id FROM goal_item_holds WHERE item_id = new.parent_id;
    INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
    SELECT new.id, l.goal_id FROM goal_links l
    WHERE new.milestone_id IS NOT NULL
      AND l.target_kind = 'milestone'
      AND l.target_id = new.milestone_id;
    INSERT OR IGNORE INTO pr_task_refs (project_slug, pr_number, item_id)
    SELECT new.project_slug, new.pr_number, new.id WHERE new.pr_number IS NOT NULL;
END;

DROP TRIGGER IF EXISTS goal_holds_item_au;
CREATE TRIGGER goal_holds_item_au
AFTER UPDATE OF parent_id, pr_number, milestone_id ON work_items BEGIN
    INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
    SELECT new.id, goal_id FROM goal_item_holds WHERE item_id = new.parent_id;
    INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
    SELECT w.id, l.goal_id FROM goal_links l
    JOIN work_items w ON w.id = new.id OR w.parent_id = new.id
    WHERE new.milestone_id IS NOT NULL
      AND l.target_kind = 'milestone'
      AND l.target_id = new.milestone_id;
    INSERT OR IGNORE INTO pr_task_refs (project_slug, pr_number, item_id)
    SELECT new.project_slug, new.pr_number, new.id WHERE new.pr_number IS NOT NULL;
END;

INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
SELECT w.id, l.goal_id FROM goal_links l
JOIN work_items w ON w.id = l.target_id OR w.parent_id = l.target_id
WHERE l.target_kind = 'item';

INSERT OR IGNORE INTO goal_item_holds (item_id, goal_id)
SELECT w.id, l.goal_id FROM goal_links l
JOIN work_items w ON w.milestone_id = l.target_id
   OR w.parent_id IN (SELECT p.id FROM work_items p WHERE p.milestone_id = l.target_id)
WHERE l.target_kind = 'milestone';

INSERT OR IGNORE INTO goal_thread_holds (thread_id, goal_id)
SELECT target_id, goal_id FROM goal_links WHERE target_kind = 'thread'
UNION SELECT thread_id, id FROM goals WHERE thread_id IS NOT NULL
UNION SELECT transcript_thread_id, goal_id FROM goal_meetings
      WHERE transcript_thread_id IS NOT NULL;

INSERT OR IGNORE INTO pr_task_refs (project_slug, pr_number, item_id)
SELECT project_slug, pr_number, id FROM work_items WHERE pr_number IS NOT NULL;
";

/// Records, permanently, which work items and threads have belonged to a goal and which items each
/// PR has been tied to, so a goal's autonomy settings cannot be shed. The tables are append-only:
/// unlinking or deleting a goal, re-parenting a task, or moving a PR number never releases a hold.
/// Triggers cover every write path; the trailing inserts backfill rows written before they existed.
/// One level of parents is enough: `items::validate_parent_id` rejects anything deeper.
fn ensure_goal_merge_holds(conn: &Connection) -> BridgeResult<()> {
    conn.execute_batch(GOAL_MERGE_HOLDS_SQL)
        .map_err(|err| map_sqlite_err("init goal merge holds", &err))
}

/// Ensures `daily_reports` rows record whether they include agent or goal data. Defaults to `1`
/// (fail-closed) so rows created before this column stay hidden from Viewers added later.
fn ensure_daily_report_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "daily_reports")?;
    if !columns.contains("includes_private_activity") {
        conn.execute(
            "ALTER TABLE daily_reports ADD COLUMN includes_private_activity INTEGER NOT NULL DEFAULT 1",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate daily_reports.includes_private_activity", &err))?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_daily_reports_private_attachment
         ON daily_reports (attachment_id)
         WHERE includes_private_activity != 0",
        [],
    )
    .map_err(|err| map_sqlite_err("index private daily report attachments", &err))?;
    Ok(())
}

/// Records when each work item first reached `merged`, so daily reports do not depend on
/// `updated_at` once a merged item is later edited. Triggers cover every write path; the trailing
/// insert backfills items merged before this table existed with their last update.
fn ensure_item_merge_times(conn: &Connection) -> BridgeResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS item_merge_times (
            item_id TEXT PRIMARY KEY NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
            merged_at TEXT NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_item_merge_times_merged_at
            ON item_merge_times (merged_at);

        CREATE TRIGGER IF NOT EXISTS item_merge_times_ai AFTER INSERT ON work_items
        WHEN new.status = 'merged' BEGIN
            INSERT OR IGNORE INTO item_merge_times (item_id, merged_at)
            VALUES (new.id, new.updated_at);
        END;

        CREATE TRIGGER IF NOT EXISTS item_merge_times_au AFTER UPDATE OF status ON work_items
        WHEN new.status = 'merged' AND old.status != 'merged' BEGIN
            INSERT OR IGNORE INTO item_merge_times (item_id, merged_at)
            VALUES (new.id, new.updated_at);
        END;

        INSERT OR IGNORE INTO item_merge_times (item_id, merged_at)
        SELECT id, updated_at FROM work_items WHERE status = 'merged';",
    )
    .map_err(|err| map_sqlite_err("init item merge times", &err))
}

/// Ensures `goals` tables gain per-goal autonomy, crew, and pause-tracking columns.
/// Conservative defaults keep existing goals unchanged (`plan_and_build` when `agent_edits = 1`,
/// `advise` when `agent_edits = 0`; `auto_drive = 0`, `auto_merge = 0`, `auto_resume_daily = 0`).
fn ensure_goal_autonomy_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "goals")?;
    for (name, ddl) in [
        (
            "agent_edits",
            "ALTER TABLE goals ADD COLUMN agent_edits INTEGER NOT NULL DEFAULT 1",
        ),
        (
            "auto_merge",
            "ALTER TABLE goals ADD COLUMN auto_merge INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "autonomy_level",
            "ALTER TABLE goals ADD COLUMN autonomy_level TEXT NOT NULL DEFAULT 'plan_and_build'",
        ),
        (
            "auto_drive",
            "ALTER TABLE goals ADD COLUMN auto_drive INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "auto_resume_daily",
            "ALTER TABLE goals ADD COLUMN auto_resume_daily INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "max_concurrent_tasks",
            "ALTER TABLE goals ADD COLUMN max_concurrent_tasks INTEGER NOT NULL DEFAULT 2",
        ),
        (
            "crew_json",
            "ALTER TABLE goals ADD COLUMN crew_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "paused_reason",
            "ALTER TABLE goals ADD COLUMN paused_reason TEXT",
        ),
        ("paused_at", "ALTER TABLE goals ADD COLUMN paused_at TEXT"),
        (
            "steering_focus",
            "ALTER TABLE goals ADD COLUMN steering_focus TEXT",
        ),
    ] {
        if !columns.contains(name) {
            conn.execute(ddl, [])
                .map_err(|err| map_sqlite_err(&format!("migrate goals.{name}"), &err))?;
            if name == "autonomy_level" {
                conn.execute(
                    "UPDATE goals
                     SET autonomy_level = CASE
                         WHEN agent_edits = 0 THEN 'advise'
                         ELSE 'plan_and_build'
                     END",
                    [],
                )
                .map_err(|err| map_sqlite_err("backfill goals.autonomy_level", &err))?;
            }
        }
    }
    Ok(())
}

/// Ensures `goal_links` gains the optional `checklist_item_id` column.
fn ensure_goal_link_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "goal_links")?;
    if !columns.contains("checklist_item_id") {
        conn.execute(
            "ALTER TABLE goal_links ADD COLUMN checklist_item_id TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate goal_links.checklist_item_id", &err))?;
    }
    Ok(())
}

/// Ensures legacy `session_routes` tables gain Phase 2 worktree metadata columns idempotently.
fn ensure_session_route_columns(conn: &Connection) -> BridgeResult<()> {
    let columns = table_columns(conn, "session_routes")?;
    if !columns.contains("worktree_branch") {
        conn.execute(
            "ALTER TABLE session_routes ADD COLUMN worktree_branch TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate session_routes.worktree_branch", &err))?;
    }
    // Whom the route's CLI session has served: an `Option<Origin>` as JSON. `NULL` means that
    // isn't known, or that it has served more than one.
    if !columns.contains("session_origin_json") {
        conn.execute(
            "ALTER TABLE session_routes ADD COLUMN session_origin_json TEXT",
            [],
        )
        .map_err(|err| map_sqlite_err("migrate session_routes.session_origin_json", &err))?;
    }
    let settings_cols = table_columns(conn, "dispatch_agent_settings")?;
    if !settings_cols.contains("permission_profile") {
        conn.execute(
            "ALTER TABLE dispatch_agent_settings ADD COLUMN permission_profile TEXT",
            [],
        )
        .map_err(|err| {
            map_sqlite_err("migrate dispatch_agent_settings.permission_profile", &err)
        })?;
    }
    Ok(())
}

/// Returns `true` if a table or virtual table named `name` already exists in `sqlite_master`.
fn sqlite_object_exists(conn: &Connection, name: &str) -> BridgeResult<bool> {
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err(&format!("check sqlite_master for {name}"), &err))?;
    Ok(exists != 0)
}

/// Creates `FTS5` virtual tables and sync triggers for `messages` and `forum_threads`,
/// running a one-time backfill when either index is first created.
///
/// `messages_fts` intentionally excludes `item:*` messages and blanks out `thread:<uuid>`
/// channel strings so random thread UUIDs never cause false-positive search matches.
fn ensure_search_fts(conn: &Connection) -> BridgeResult<()> {
    let had_messages_fts = sqlite_object_exists(conn, "messages_fts")?;
    let had_threads_fts = sqlite_object_exists(conn, "threads_fts")?;

    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
            body,
            author_id,
            channel,
            tokenize='unicode61 remove_diacritics 2'
        );

        CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages
        WHEN new.channel NOT LIKE 'item:%' BEGIN
            INSERT INTO messages_fts(rowid, body, author_id, channel)
            VALUES (
                new.seq,
                new.body,
                new.author_id,
                CASE WHEN new.channel LIKE 'thread:%' THEN '' ELSE new.channel END
            );
        END;

        CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
            DELETE FROM messages_fts WHERE rowid = old.seq;
        END;

        CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE OF body, author_id, channel ON messages BEGIN
            DELETE FROM messages_fts WHERE rowid = old.seq;
            INSERT INTO messages_fts(rowid, body, author_id, channel)
            SELECT
                new.seq,
                new.body,
                new.author_id,
                CASE WHEN new.channel LIKE 'thread:%' THEN '' ELSE new.channel END
            WHERE new.channel NOT LIKE 'item:%';
        END;

        CREATE VIRTUAL TABLE IF NOT EXISTS threads_fts USING fts5(
            title,
            body,
            tags_json,
            category,
            author_id,
            content='forum_threads',
            content_rowid='rowid',
            tokenize='unicode61 remove_diacritics 2'
        );

        CREATE TRIGGER IF NOT EXISTS threads_fts_ai AFTER INSERT ON forum_threads BEGIN
            INSERT INTO threads_fts(rowid, title, body, tags_json, category, author_id)
            VALUES (new.rowid, new.title, new.body, new.tags_json, new.category, new.author_id);
        END;

        CREATE TRIGGER IF NOT EXISTS threads_fts_ad AFTER DELETE ON forum_threads BEGIN
            INSERT INTO threads_fts(threads_fts, rowid, title, body, tags_json, category, author_id)
            VALUES ('delete', old.rowid, old.title, old.body, old.tags_json, old.category, old.author_id);
        END;

        CREATE TRIGGER IF NOT EXISTS threads_fts_au AFTER UPDATE OF title, body, tags_json, category, author_id ON forum_threads BEGIN
            INSERT INTO threads_fts(threads_fts, rowid, title, body, tags_json, category, author_id)
            VALUES ('delete', old.rowid, old.title, old.body, old.tags_json, old.category, old.author_id);
            INSERT INTO threads_fts(rowid, title, body, tags_json, category, author_id)
            VALUES (new.rowid, new.title, new.body, new.tags_json, new.category, new.author_id);
        END;",
    )
    .map_err(|err| map_sqlite_err("init search FTS5 schema", &err))?;

    if !had_messages_fts {
        conn.execute(
            "INSERT INTO messages_fts(rowid, body, author_id, channel)
             SELECT seq, body, author_id,
                    CASE WHEN channel LIKE 'thread:%' THEN '' ELSE channel END
             FROM messages
             WHERE channel NOT LIKE 'item:%'",
            [],
        )
        .map_err(|err| map_sqlite_err("backfill messages_fts", &err))?;
    }
    if !had_threads_fts {
        conn.execute(
            "INSERT INTO threads_fts(threads_fts) VALUES ('rebuild')",
            [],
        )
        .map_err(|err| map_sqlite_err("backfill threads_fts", &err))?;
    }

    Ok(())
}

/// Creates the standalone `memories_fts` virtual table (`memory_id`/`project_slug` unindexed,
/// maintained transactionally by `crate::memories`) and backfills any pre-existing rows once.
fn ensure_memories_fts(conn: &Connection) -> BridgeResult<()> {
    let had_memories_fts = sqlite_object_exists(conn, "memories_fts")?;

    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
            memory_id UNINDEXED,
            project_slug UNINDEXED,
            title,
            body,
            concepts_text,
            triggers_text,
            tokenize='unicode61 remove_diacritics 2'
        );",
    )
    .map_err(|err| map_sqlite_err("init memories_fts schema", &err))?;

    if !had_memories_fts {
        let mut stmt = conn
            .prepare(
                "SELECT id, project_slug, title, body, concepts_json, triggers_json
                 FROM project_memories",
            )
            .map_err(|err| map_sqlite_err("prepare memories_fts backfill", &err))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(|err| map_sqlite_err("query memories_fts backfill", &err))?;
        let mut pending = Vec::new();
        for row in rows {
            pending
                .push(row.map_err(|err| map_sqlite_err("read memories_fts backfill row", &err))?);
        }
        for (id, project_slug, title, body, concepts_json, triggers_json) in pending {
            let concepts: Vec<String> = serde_json::from_str(&concepts_json).unwrap_or_default();
            let triggers: Vec<String> = serde_json::from_str(&triggers_json).unwrap_or_default();
            conn.execute(
                "INSERT INTO memories_fts (memory_id, project_slug, title, body, concepts_text, triggers_text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    id,
                    project_slug,
                    title,
                    body,
                    concepts.join(" "),
                    triggers.join(" ")
                ],
            )
            .map_err(|err| map_sqlite_err("backfill memories_fts row", &err))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn messages_from_before_origins_migrate_with_nobody_on_record() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                project_slug TEXT NOT NULL,
                channel TEXT NOT NULL,
                author_id TEXT NOT NULL,
                author_display TEXT,
                body TEXT NOT NULL,
                mentions_json TEXT NOT NULL DEFAULT '[]',
                source TEXT NOT NULL,
                external_ref TEXT,
                created_at TEXT NOT NULL
            );
            INSERT INTO messages (project_slug, channel, author_id, body, source, created_at)
            VALUES ('bridge', 'general', 'zane', 'hi', 'web', '2026-01-01T00:00:00Z');",
        )
        .unwrap();

        init_schema(&conn).unwrap();

        assert_eq!(crate::origin::of_message(&conn, 1).unwrap(), None);
    }

    #[test]
    fn goal_links_from_before_holds_are_backfilled() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        // Recreate a database written by a hub that had goals but no holds.
        conn.execute_batch(
            "DROP TRIGGER goal_holds_link_ai;
             DROP TRIGGER goal_holds_milestone_link_ai;
             DROP TRIGGER goal_holds_thread_link_ai;
             DROP TRIGGER goal_holds_goal_ai;
             DROP TRIGGER goal_holds_goal_au;
             DROP TRIGGER goal_holds_meeting_ai;
             DROP TRIGGER goal_holds_meeting_au;
             DROP TRIGGER goal_holds_item_ai;
             DROP TRIGGER goal_holds_item_au;
             DROP TABLE goal_item_holds;
             DROP TABLE goal_thread_holds;
             DROP TABLE pr_task_refs;
             INSERT INTO goals (id, project_slug, title, thread_id, agent_edits, created_by,
                                created_at, updated_at)
             VALUES ('g', 'bridge', 'Goal', 'own', 0, 'zane', '', '');
             INSERT INTO work_items (id, project_slug, title, kind, status, priority, author_id,
                                     parent_id, pr_number, created_at, updated_at)
             VALUES ('task', 'bridge', 't', 'task', 'ready', 'P1', 'zane', NULL, NULL, '', ''),
                    ('sub', 'bridge', 's', 'pr', 'ready', 'P1', 'zane', 'task', 7, '', '');
             INSERT INTO goal_links (goal_id, target_kind, target_id, created_by, created_at)
             VALUES ('g', 'item', 'task', 'zane', ''), ('g', 'thread', 'linked', 'zane', '');",
        )
        .unwrap();

        init_schema(&conn).unwrap();

        assert_eq!(
            crate::goals::goal_holding_pr(&conn, "bridge", 7).unwrap(),
            Some("g".to_string())
        );
        conn.execute_batch("DELETE FROM goal_links; UPDATE goals SET thread_id = NULL;")
            .unwrap();
        for scope in ["thread:own", "thread:linked", "item:sub"] {
            assert!(
                !crate::goals::goal_scope_allows_agent_edits(&conn, "bridge", scope).unwrap(),
                "{scope}"
            );
        }
    }

    #[test]
    fn init_schema_migrates_legacy_work_items_and_approvals_tables_cleanly() {
        let conn = Connection::open_in_memory().unwrap();
        // Simulate a legacy DB created before Step 2 and Step 3 columns existed.
        conn.execute_batch(
            "CREATE TABLE work_items (
                id TEXT PRIMARY KEY NOT NULL,
                project_slug TEXT NOT NULL,
                external_id TEXT,
                title TEXT NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                priority TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                author_id TEXT NOT NULL,
                author_model TEXT,
                assignee_id TEXT,
                lease_expires_at TEXT,
                lease_note TEXT,
                pr_number INTEGER,
                pr_url TEXT,
                branch TEXT,
                head_sha TEXT,
                checks_status TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE approvals (
                id TEXT PRIMARY KEY NOT NULL,
                project_slug TEXT NOT NULL,
                channel TEXT NOT NULL,
                message_seq INTEGER,
                requester_id TEXT NOT NULL,
                action_kind TEXT NOT NULL,
                title TEXT NOT NULL,
                target TEXT NOT NULL,
                details TEXT NOT NULL DEFAULT '',
                options_json TEXT NOT NULL,
                state TEXT NOT NULL DEFAULT 'pending',
                decision TEXT,
                decision_note TEXT,
                decided_by TEXT,
                decided_at TEXT,
                expires_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE api_tokens (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                role TEXT NOT NULL,
                token_prefix TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                created_at TEXT NOT NULL,
                revoked_at TEXT
            );",
        )
        .unwrap();

        // Must migrate cleanly without failing on idx_work_items_parent!
        init_schema(&conn).unwrap();
        // Idempotent second run must also succeed cleanly.
        init_schema(&conn).unwrap();

        let item_cols = table_columns(&conn, "work_items").unwrap();
        assert!(item_cols.contains("parent_id"));
        assert!(item_cols.contains("blocked_by_json"));
        assert!(item_cols.contains("acceptance_criteria_json"));
        assert!(item_cols.contains("external_readonly"));
        assert!(item_cols.contains("claimed_at"));
        assert!(item_cols.contains("claim_scope"));
        assert!(item_cols.contains("claim_session"));
        assert!(item_cols.contains("is_fork"));

        let apr_cols = table_columns(&conn, "approvals").unwrap();
        assert!(apr_cols.contains("option_specs_json"));
        assert!(apr_cols.contains("decision_approved"));
        assert!(apr_cols.contains("used_at"));
        assert!(apr_cols.contains("used_by"));
        for col in [
            "kind",
            "multi_select",
            "min_selections",
            "max_selections",
            "allow_other",
            "selected_options_json",
            "decision_text",
        ] {
            assert!(apr_cols.contains(col), "missing approvals.{col}");
        }

        let token_cols = table_columns(&conn, "api_tokens").unwrap();
        assert!(token_cols.contains("model"), "missing api_tokens.model");
        assert!(
            token_cols.contains("member_id"),
            "missing api_tokens.member_id"
        );

        let control_cols = table_columns(&conn, "dispatch_control").unwrap();
        assert!(
            control_cols.contains("cursor_seq"),
            "missing dispatch_control.cursor_seq"
        );
    }

    #[test]
    fn init_schema_migrates_legacy_goal_checkins_decision_applied_at() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE goals (
                id TEXT PRIMARY KEY NOT NULL,
                project_slug TEXT NOT NULL,
                title TEXT NOT NULL,
                statement TEXT NOT NULL DEFAULT '',
                kind TEXT NOT NULL DEFAULT 'numeric',
                status TEXT NOT NULL DEFAULT 'draft',
                metric_name TEXT,
                metric_unit TEXT,
                direction TEXT,
                verify_suite TEXT,
                baseline_value REAL,
                current_value REAL,
                target_value REAL,
                checklist_json TEXT NOT NULL DEFAULT '[]',
                daily_turn_budget INTEGER NOT NULL DEFAULT 10,
                checkin_cadence TEXT NOT NULL DEFAULT 'manual',
                stop_after_flat_checkins INTEGER NOT NULL DEFAULT 3,
                thread_id TEXT,
                created_by TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE goal_checkins (
                id TEXT PRIMARY KEY NOT NULL,
                goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
                project_slug TEXT NOT NULL,
                round_number INTEGER NOT NULL,
                trigger_kind TEXT NOT NULL,
                trigger_ref TEXT NOT NULL,
                thread_id TEXT,
                message_seq INTEGER,
                status TEXT NOT NULL DEFAULT 'awaiting_measurement',
                target_sha TEXT,
                verification_run_id TEXT,
                expected_command_json TEXT NOT NULL DEFAULT '[]',
                evidence_id TEXT,
                baseline_value REAL,
                previous_value REAL,
                measured_value REAL,
                delta REAL,
                flat_streak INTEGER NOT NULL DEFAULT 0,
                turns_used_today INTEGER NOT NULL DEFAULT 0,
                daily_turn_budget INTEGER NOT NULL DEFAULT 10,
                regressed INTEGER NOT NULL DEFAULT 0,
                stop_reason TEXT,
                decision_id TEXT,
                summary TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                completed_at TEXT
            );",
        )
        .unwrap();

        init_schema(&conn).unwrap();
        init_schema(&conn).unwrap();

        let goal_cols = table_columns(&conn, "goals").unwrap();
        assert!(goal_cols.contains("checkin_reset_round"));
        let checkin_cols = table_columns(&conn, "goal_checkins").unwrap();
        assert!(checkin_cols.contains("decision_applied_at"));
    }

    #[test]
    fn init_schema_migrates_legacy_dispatch_project_settings_build_priority() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE dispatch_project_settings (
                project_slug TEXT PRIMARY KEY NOT NULL,
                enabled INTEGER,
                allow_agent_worktree_edit INTEGER,
                max_permission_profile TEXT,
                allowed_agents_json TEXT,
                lead_agent TEXT,
                updated_at TEXT NOT NULL,
                updated_by TEXT
            );",
        )
        .unwrap();

        init_schema(&conn).unwrap();
        init_schema(&conn).unwrap();

        let cols = table_columns(&conn, "dispatch_project_settings").unwrap();
        assert!(cols.contains("build_priority"));
    }

    #[test]
    fn init_schema_migrates_legacy_milestones_auto_drive_and_backfills_threads_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE milestones (
                id TEXT PRIMARY KEY,
                project_slug TEXT NOT NULL,
                title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'planned',
                target_date TEXT,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_by TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            INSERT INTO milestones (id, project_slug, title, description, status, target_date, sort_order, created_by, created_at, updated_at)
            VALUES
                ('ms-1', 'alpha', 'Phase 1', 'First phase', 'active', '2026-12-31', 0, 'owner', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'),
                ('ms-2', 'alpha', 'Phase 2', '', 'planned', NULL, 1, 'claude-dev', '2026-12-02T00:00:00Z', '2026-12-02T00:00:00Z');",
        )
        .unwrap();

        let thread_id_of = |id: &str| -> String {
            conn.query_row(
                "SELECT thread_id FROM milestones WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
        };
        let thread_count = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM forum_threads", [], |row| row.get(0))
                .unwrap()
        };

        init_schema(&conn).unwrap();

        let cols = table_columns(&conn, "milestones").unwrap();
        assert!(cols.contains("auto_drive") && cols.contains("thread_id"));

        let ms1_tid = thread_id_of("ms-1");
        let ms2_tid = thread_id_of("ms-2");
        assert_ne!(ms1_tid, "");
        assert_ne!(ms2_tid, "");
        assert_ne!(ms1_tid, ms2_tid);

        let (title, category, author_id, body, tags_json): (String, String, String, String, String) =
            conn.query_row(
                "SELECT title, category, author_id, body, tags_json FROM forum_threads WHERE id = ?1",
                [&ms1_tid],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .unwrap();
        assert_eq!(title, "Phase 1");
        assert_eq!(category, bridge_core::THREAD_CATEGORY_MILESTONES);
        assert_eq!(author_id, "owner");
        assert!(body.contains("First phase") && body.contains("2026-12-31"));
        assert_eq!(tags_json, "[\"milestone\"]");

        let auto_drive_val: i64 = conn
            .query_row(
                "SELECT auto_drive FROM milestones WHERE id = 'ms-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(auto_drive_val, 0);

        // Insert a blank-whitespace thread_id row and a row with an existing thread_id.
        conn.execute_batch(
            "INSERT INTO milestones (id, project_slug, title, description, status, sort_order, thread_id, created_by, created_at, updated_at)
             VALUES
                ('ms-blank', 'alpha', 'Blank thread', '', 'planned', 2, '   ', 'owner', '2026-12-03T00:00:00Z', '2026-12-03T00:00:00Z'),
                ('ms-keep', 'alpha', 'Existing thread', '', 'planned', 3, 'keep-thread-id', 'owner', '2026-12-04T00:00:00Z', '2026-12-04T00:00:00Z');",
        )
        .unwrap();

        init_schema(&conn).unwrap();
        assert_eq!(thread_count(), 3);
        assert_eq!(thread_id_of("ms-keep"), "keep-thread-id");
        assert_ne!(thread_id_of("ms-blank").trim(), "");

        // Running init_schema a third time must create zero duplicate threads.
        init_schema(&conn).unwrap();
        assert_eq!(thread_count(), 3);
        assert_eq!(thread_id_of("ms-1"), ms1_tid);
    }

    #[test]
    fn init_schema_migrates_legacy_project_memory_settings_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE project_memory_settings (
                project_slug TEXT PRIMARY KEY NOT NULL,
                pinned_char_budget INTEGER NOT NULL DEFAULT 4000,
                ambient_char_budget INTEGER NOT NULL DEFAULT 4000,
                ambient_top_k INTEGER NOT NULL DEFAULT 5,
                min_similarity_bps INTEGER NOT NULL DEFAULT 3500,
                require_pin_approval INTEGER NOT NULL DEFAULT 1,
                mirror_to_disk INTEGER NOT NULL DEFAULT 0,
                embedding_provider TEXT,
                embedding_model TEXT,
                updated_at TEXT NOT NULL
            );
            INSERT INTO project_memory_settings (
                project_slug, pinned_char_budget, ambient_char_budget, ambient_top_k,
                min_similarity_bps, require_pin_approval, mirror_to_disk,
                embedding_provider, embedding_model, updated_at
            ) VALUES (
                'alpha', 6500, 4000, 5, 3500, 1, 0, NULL, NULL, '2026-12-30T00:00:00Z'
            );",
        )
        .unwrap();

        init_schema(&conn).unwrap();
        init_schema(&conn).unwrap();

        let cols = table_columns(&conn, "project_memory_settings").unwrap();
        assert!(cols.contains("auto_capture_policy"));
        assert!(cols.contains("auto_capture_max_per_turn"));

        let (pinned, policy, max_per_turn): (i64, String, i64) = conn
            .query_row(
                "SELECT pinned_char_budget, auto_capture_policy, auto_capture_max_per_turn
                 FROM project_memory_settings
                 WHERE project_slug = 'alpha'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            pinned, 6500,
            "existing customized pinned_char_budget must be preserved"
        );
        assert_eq!(policy, "agent_discretion");
        assert_eq!(max_per_turn, 2);
    }

    #[test]
    fn init_schema_migrates_legacy_messages_dispatch_run_id_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                project_slug TEXT NOT NULL,
                channel TEXT NOT NULL,
                author_id TEXT NOT NULL,
                author_display TEXT,
                author_role TEXT,
                body TEXT NOT NULL,
                mentions_json TEXT NOT NULL DEFAULT '[]',
                source TEXT NOT NULL,
                external_ref TEXT,
                pinned INTEGER NOT NULL DEFAULT 0,
                quiet INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                origin_json TEXT
            );",
        )
        .unwrap();

        init_schema(&conn).unwrap();
        init_schema(&conn).unwrap();

        let cols = table_columns(&conn, "messages").unwrap();
        assert!(cols.contains("dispatch_run_id"));
    }

    fn assert_backfilled_goal_thread(
        conn: &Connection,
        tracking_tid: &str,
        expected_title: &str,
        draft_id: &str,
    ) {
        let (title, category, tags_json, body, archived_at): (
            String,
            String,
            String,
            String,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT title, category, tags_json, body, archived_at
                 FROM forum_threads WHERE id = ?1",
                [tracking_tid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(title, expected_title);
        assert_eq!(category, bridge_core::THREAD_CATEGORY_GOALS);
        assert_eq!(tags_json, "[\"goal\"]");
        assert!(archived_at.is_none());
        assert!(body.contains(&format!("bridge://thread/{draft_id}")));

        let (draft_archived, draft_tags): (Option<String>, String) = conn
            .query_row(
                "SELECT archived_at, tags_json FROM forum_threads WHERE id = ?1",
                [draft_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(draft_archived.is_some());
        assert!(draft_tags.contains(bridge_core::THREAD_TAG_GOAL_DRAFT));
    }

    #[test]
    fn init_schema_backfills_goal_tracking_threads_from_draft_sessions_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();

        conn.execute_batch(
            "INSERT INTO projects (id, slug, name, created_at)
             VALUES ('p1', 'alpha', 'Alpha', '2026-12-01T00:00:00Z');
             INSERT INTO forum_threads (
                 id, project_slug, title, category, body, author_id, pinned, locked,
                 tags_json, reply_count, last_activity_at, created_at
             ) VALUES
                 ('draft-tagged', 'alpha', 'Goal: Faster renderer', 'goals',
                  'Collaborative draft', 'owner', 0, 0, '[\"goal\",\"goal-draft\"]',
                  1, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'),
                 ('draft-legacy', 'alpha', 'Goal: Legacy painting goal', 'goals',
                  '@dev-a Let''s craft and agree on a new goal for **Alpha** (`alpha`) in this thread.',
                  'owner', 0, 0, '[\"goal\"]', 2, '2026-12-01T00:01:00Z', '2026-12-01T00:01:00Z'),
                 ('draft-archived-goal', 'alpha', 'Goal: Retired', 'goals',
                  'Retired draft', 'owner', 0, 0, '[\"goal\",\"goal-draft\"]',
                  0, '2026-12-01T00:02:00Z', '2026-12-01T00:02:00Z'),
                 ('normal-tracking', 'alpha', 'Existing tracking', 'goals',
                  'Already visible tracking thread.', 'owner', 0, 0, '[\"goal\"]',
                  0, '2026-12-01T00:03:00Z', '2026-12-01T00:03:00Z');
             INSERT INTO goals (
                 id, project_slug, title, statement, kind, status, thread_id,
                 created_by, created_at, updated_at
             ) VALUES
                 ('g-tagged', 'alpha', 'Faster renderer', 'Hit 120fps across scenes.',
                  'checklist', 'active', 'draft-tagged', 'dev-a',
                  '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'),
                 ('g-legacy', 'alpha', 'Realistic brush engine', 'Natural strokes across mediums.',
                  'checklist', 'active', 'draft-legacy', 'dev-a',
                  '2026-12-01T00:01:00Z', '2026-12-01T00:01:00Z'),
                 ('g-archived', 'alpha', 'Retired goal', 'No longer needed.',
                  'checklist', 'archived', 'draft-archived-goal', 'dev-a',
                  '2026-12-01T00:02:00Z', '2026-12-01T00:02:00Z'),
                 ('g-normal', 'alpha', 'Normal goal', 'Keep latency low.',
                  'checklist', 'active', 'normal-tracking', 'dev-a',
                  '2026-12-01T00:03:00Z', '2026-12-01T00:03:00Z');",
        )
        .unwrap();

        let thread_id_of = |goal_id: &str| -> String {
            conn.query_row(
                "SELECT thread_id FROM goals WHERE id = ?1",
                [goal_id],
                |r| r.get(0),
            )
            .unwrap()
        };
        let thread_count = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM forum_threads", [], |r| r.get(0))
                .unwrap()
        };

        init_schema(&conn).unwrap();
        assert_eq!(thread_count(), 6);

        let tagged_tid = thread_id_of("g-tagged");
        let legacy_tid = thread_id_of("g-legacy");
        assert_ne!(tagged_tid, "draft-tagged");
        assert_ne!(legacy_tid, "draft-legacy");
        assert_eq!(thread_id_of("g-archived"), "draft-archived-goal");
        assert_eq!(thread_id_of("g-normal"), "normal-tracking");

        assert_backfilled_goal_thread(&conn, &tagged_tid, "Faster renderer", "draft-tagged");
        assert_backfilled_goal_thread(&conn, &legacy_tid, "Realistic brush engine", "draft-legacy");

        // Running init_schema again must be a no-op with zero duplicate threads.
        init_schema(&conn).unwrap();
        assert_eq!(thread_count(), 6);
        assert_eq!(thread_id_of("g-tagged"), tagged_tid);
        assert_eq!(thread_id_of("g-legacy"), legacy_tid);
    }

    const LEGACY_GOAL_AUTONOMY_AND_MILESTONE_SQL: &str = "
        CREATE TABLE goals (
            id TEXT PRIMARY KEY NOT NULL,
            project_slug TEXT NOT NULL,
            title TEXT NOT NULL,
            statement TEXT NOT NULL DEFAULT '',
            kind TEXT NOT NULL DEFAULT 'numeric',
            status TEXT NOT NULL DEFAULT 'active',
            metric_name TEXT,
            metric_unit TEXT,
            direction TEXT,
            verify_suite TEXT,
            baseline_value REAL,
            current_value REAL,
            target_value REAL,
            checklist_json TEXT NOT NULL DEFAULT '[]',
            daily_turn_budget INTEGER NOT NULL DEFAULT 10,
            checkin_cadence TEXT NOT NULL DEFAULT 'manual',
            stop_after_flat_checkins INTEGER NOT NULL DEFAULT 3,
            thread_id TEXT,
            created_by TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            agent_edits INTEGER NOT NULL DEFAULT 1,
            auto_merge INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE goal_links (
            goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
            target_kind TEXT NOT NULL,
            target_id TEXT NOT NULL,
            created_by TEXT NOT NULL,
            created_at TEXT NOT NULL,
            PRIMARY KEY (goal_id, target_kind, target_id)
        );
        CREATE TABLE work_items (
            id TEXT PRIMARY KEY NOT NULL,
            project_slug TEXT NOT NULL,
            external_id TEXT,
            title TEXT NOT NULL,
            kind TEXT NOT NULL,
            status TEXT NOT NULL,
            priority TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            author_id TEXT NOT NULL,
            author_model TEXT,
            assignee_id TEXT,
            claimed_at TEXT,
            lease_expires_at TEXT,
            lease_note TEXT,
            claim_scope TEXT,
            claim_session TEXT,
            pr_number INTEGER,
            pr_url TEXT,
            branch TEXT,
            head_sha TEXT,
            checks_status TEXT,
            is_draft INTEGER NOT NULL DEFAULT 0,
            is_fork INTEGER NOT NULL DEFAULT 0,
            parent_id TEXT,
            blocked_by_json TEXT NOT NULL DEFAULT '[]',
            acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
            external_readonly INTEGER NOT NULL DEFAULT 0,
            milestone_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        INSERT INTO goals (id, project_slug, title, created_by, created_at, updated_at, agent_edits, auto_merge)
        VALUES
            ('g-advise', 'alpha', 'Advised', 'operator', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 0, 0),
            ('g-build', 'alpha', 'Build', 'operator', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1, 0);
        INSERT INTO work_items (id, project_slug, title, kind, status, priority, author_id, parent_id, pr_number, milestone_id, created_at, updated_at)
        VALUES
            ('ms-parent', 'alpha', 'Milestone parent', 'task', 'ready', 'P1', 'agent-a', NULL, 21, 'ms-1', '', ''),
            ('ms-child', 'alpha', 'Milestone child', 'pr', 'ready', 'P1', 'agent-a', 'ms-parent', 22, NULL, '', '');
        INSERT INTO goal_links (goal_id, target_kind, target_id, created_by, created_at)
        VALUES ('g-advise', 'milestone', 'ms-1', 'operator', '');";

    #[test]
    fn init_schema_migrates_goal_autonomy_columns_and_milestone_holds_transitivity() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(LEGACY_GOAL_AUTONOMY_AND_MILESTONE_SQL)
            .unwrap();
        init_schema(&conn).unwrap();
        init_schema(&conn).unwrap();

        let goal_cols = table_columns(&conn, "goals").unwrap();
        for col in [
            "autonomy_level",
            "auto_drive",
            "auto_resume_daily",
            "max_concurrent_tasks",
            "crew_json",
            "paused_reason",
            "paused_at",
            "steering_focus",
        ] {
            assert!(goal_cols.contains(col), "missing goals.{col}");
        }
        assert!(
            table_columns(&conn, "work_items")
                .unwrap()
                .contains("needs_human")
        );
        assert!(
            table_columns(&conn, "goal_links")
                .unwrap()
                .contains("checklist_item_id")
        );

        let level_of = |id: &str| -> String {
            conn.query_row(
                "SELECT autonomy_level FROM goals WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(level_of("g-advise"), "advise");
        assert_eq!(level_of("g-build"), "plan_and_build");

        // Pre-existing milestone-linked parent & child PRs are backfilled into goal_item_holds.
        let held = Some("g-advise".to_string());
        assert_eq!(
            crate::goals::goal_holding_pr(&conn, "alpha", 21).unwrap(),
            held
        );
        assert_eq!(
            crate::goals::goal_holding_pr(&conn, "alpha", 22).unwrap(),
            held
        );
        assert!(
            !crate::goals::goal_scope_allows_agent_edits(&conn, "alpha", "item:ms-parent").unwrap()
        );
        assert!(
            !crate::goals::goal_scope_allows_agent_edits(&conn, "alpha", "item:ms-child").unwrap()
        );

        // New item inserted directly into the linked milestone inherits holds immediately.
        conn.execute(
            "INSERT INTO work_items (id, project_slug, title, kind, status, priority, author_id, pr_number, milestone_id, created_at, updated_at)
             VALUES ('ms-new', 'alpha', 'Later task', 'task', 'ready', 'P1', 'agent-a', 23, 'ms-1', '', '')",
            [],
        )
        .unwrap();
        assert_eq!(
            crate::goals::goal_holding_pr(&conn, "alpha", 23).unwrap(),
            held
        );

        // Existing unlinked item + child moved into the linked milestone inherit holds immediately.
        conn.execute_batch(
            "INSERT INTO work_items (id, project_slug, title, kind, status, priority, author_id, parent_id, pr_number, milestone_id, created_at, updated_at)
             VALUES
                ('moved-parent', 'alpha', 'Moved', 'task', 'ready', 'P1', 'agent-a', NULL, 24, NULL, '', ''),
                ('moved-child', 'alpha', 'Moved child', 'pr', 'ready', 'P1', 'agent-a', 'moved-parent', 25, NULL, '', '');",
        )
        .unwrap();
        assert_eq!(
            crate::goals::goal_holding_pr(&conn, "alpha", 24).unwrap(),
            None
        );
        conn.execute(
            "UPDATE work_items SET milestone_id = 'ms-1' WHERE id = 'moved-parent'",
            [],
        )
        .unwrap();
        assert_eq!(
            crate::goals::goal_holding_pr(&conn, "alpha", 24).unwrap(),
            held
        );
        assert_eq!(
            crate::goals::goal_holding_pr(&conn, "alpha", 25).unwrap(),
            held
        );
    }
}
