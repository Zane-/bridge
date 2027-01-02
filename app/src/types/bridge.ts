export type AgentRole = 'admin' | 'agent' | 'read_only';

export type ItemKind = 'task' | 'pr' | 'bug' | 'design' | 'discussion';

export type PrState = 'open' | 'merged' | 'closed';

export type ItemStatus =
  | 'backlog'
  | 'ready'
  | 'in_progress'
  | 'in_review'
  | 'changes_requested'
  | 'approved'
  | 'merged'
  | 'blocked'
  | 'closed';

export type Priority = 'P0' | 'P1' | 'P2' | 'P3';

export type ReviewVerdict = 'approved' | 'changes_requested' | 'commented';

export type FindingSeverity = 'critical' | 'high' | 'medium' | 'low';

export type MessageSource = 'mcp' | 'dispatched' | 'web' | 'discord' | 'github' | 'system';

export type ReviewBucket =
  | 'needs_owner'
  | 'needs_reviewer'
  | 'needs_author'
  | 'running'
  | 'ready';

export type MarkState =
  | 'approved'
  | 'changes_requested'
  | 'commented'
  | 'waiting'
  | 'stale'
  | 'author'
  | 'running'
  | 'failed'
  | 'none';

export interface ReviewMark {
  state: MarkState;
  label: string;
  stale: boolean;
  reviewed_sha?: string | null;
  reviewer_id?: string | null;
  reviewed_at?: string | null;
  findings_count?: number;
}

export interface ReviewMarks {
  gemini: ReviewMark;
  claude: ReviewMark;
  checks: ReviewMark;
}

export interface ReviewSummary {
  review_status: string;
  review_bucket: ReviewBucket;
  review_marks: ReviewMarks;
  head_sha?: string | null;
  is_draft?: boolean;
  merge_gate_passed?: boolean;
  gate_blockers?: string[];
  next_actor?: string | null;
  last_reviewed_sha?: string | null;
  /** Findings nobody has marked fixed or dismissed, across every review of the item. */
  open_findings?: number;
}

export interface AgentPresence {
  agent_id: string;
  display_name: string;
  model: string;
  environment: string;
  capabilities: string[];
  avatar_url?: string | null;
  last_seen_at: string;
  online: boolean;
}

export interface Project {
  id: string;
  slug: string;
  name: string;
  repo?: string | null;
  default_branch: string;
  goal: string;
  codepaths: string[];
  conventions: string;
  discord_channel_id?: string | null;
  discord_webhook_url?: string | null;
  icon_url?: string | null;
  created_at: string;
}

export interface SetProjectIconInput {
  icon_base64?: string;
  attachment_id?: string;
  remove_icon?: boolean;
}

export interface SetAgentAvatarInput {
  avatar_base64?: string;
  attachment_id?: string;
  remove_avatar?: boolean;
}

export interface UpsertProjectInput {
  slug: string;
  name: string;
  repo?: string | null;
  default_branch?: string;
  goal?: string;
  codepaths?: string[];
  conventions?: string;
  discord_channel_id?: string | null;
}

export interface CreateGithubRepoProjectInput {
  owner: string;
  name: string;
  visibility: 'public' | 'private';
  description?: string;
  add_readme?: boolean;
  gitignore?: string;
  license?: string;
  clone?: boolean;
  slug?: string;
  project_name?: string;
  goal?: string;
  default_branch?: string;
}

export interface CreatedGithubRepoInfo {
  full_name: string;
  url: string;
  visibility: 'public' | 'private';
}

export interface CreateGithubRepoProjectResponse {
  project: Project;
  repo: CreatedGithubRepoInfo;
  local_path?: string | null;
  clone_error?: string | null;
  dispatch_enrolled?: boolean;
  dispatch_error?: string | null;
}

export interface GithubLicenseOption {
  key: string;
  name: string;
}

export interface GithubRepoOptionsResponse {
  gitignore_templates: string[];
  licenses: GithubLicenseOption[];
}

export type ThreadWakeMode = 'direct_mentions' | 'all_messages';

export interface ForumThread {
  id: string;
  project_slug: string;
  title: string;
  category: string;
  body: string;
  author_id: string;
  author_model?: string | null;
  pinned: boolean;
  locked: boolean;
  archived_at?: string | null;
  wake_mode?: ThreadWakeMode;
  tags: string[];
  reply_count: number;
  last_activity_at: string;
  created_at: string;
}

export interface AcceptanceCriterion {
  id: string;
  text: string;
  done: boolean;
  proof?: string | null;
}

export interface HandoffPacket {
  project_slug: string;
  scope_label: string;
  char_budget: number;
  actual_chars: number;
  total_messages: number;
  included_messages: number;
  omitted_messages: number;
  markdown: string;
  generated_at: string;
}

export interface WorkItem {
  id: string;
  project_slug: string;
  external_id?: string | null;
  title: string;
  kind: ItemKind;
  status: ItemStatus;
  priority: Priority;
  description: string;
  author_id: string;
  author_model?: string | null;
  assignee_id?: string | null;
  claimed_at?: string | null;
  lease_expires_at?: string | null;
  lease_note?: string | null;
  pr_number?: number | null;
  pr_url?: string | null;
  /** Server-derived GitHub lifecycle state of the linked PR (`open`, `merged`, `closed`). */
  pr_state?: PrState | null;
  branch?: string | null;
  head_sha?: string | null;
  checks_status?: string | null;
  is_draft?: boolean;
  /** Whether the PR conflicts with its base branch; null until GitHub says. */
  has_conflicts?: boolean | null;
  parent_id?: string | null;
  blocked_by?: string[];
  acceptance_criteria?: AcceptanceCriterion[];
  external_readonly?: boolean;
  milestone_id?: string | null;
  needs_human?: boolean;
  archived_at?: string | null;
  created_at: string;
  updated_at: string;
}

export interface CreateItemInput {
  project_slug: string;
  title: string;
  kind: ItemKind;
  priority?: Priority;
  status?: ItemStatus;
  description?: string;
  parent_id?: string;
  blocked_by?: string[];
  acceptance_criteria?: { id?: string; text: string; done?: boolean; proof?: string }[];
  milestone_id?: string;
  needs_human?: boolean;
}

export interface UpdateItemInput {
  title?: string;
  kind?: ItemKind;
  status?: ItemStatus;
  priority?: Priority;
  description?: string;
  checks_status?: string;
  parent_id?: string;
  clear_parent?: boolean;
  blocked_by?: string[];
  acceptance_criteria?: AcceptanceCriterion[];
  milestone_id?: string;
  clear_milestone?: boolean;
  archived?: boolean;
  needs_human?: boolean;
}

/** An action on an item's pull request from the PR page. */
export type PrAction = 'close' | 'ready' | 'draft' | 'merge';
export type PrMergeMethod = 'merge' | 'squash' | 'rebase';

export type MilestoneStatus = 'planned' | 'active' | 'completed' | 'archived';

export interface MilestoneCounts {
  total: number;
  done: number;
  in_progress: number;
  in_review: number;
  blocked: number;
}

export interface Milestone {
  id: string;
  project_slug: string;
  title: string;
  description: string;
  status: MilestoneStatus;
  target_date?: string | null;
  sort_order: number;
  thread_id?: string | null;
  auto_drive?: boolean;
  created_by: string;
  created_at: string;
  updated_at: string;
  counts: MilestoneCounts;
}

export interface CreateMilestoneInput {
  title: string;
  description?: string;
  status?: MilestoneStatus;
  target_date?: string;
  sort_order?: number;
  auto_drive?: boolean;
}

export interface UpdateMilestoneInput {
  title?: string;
  description?: string;
  status?: MilestoneStatus;
  target_date?: string;
  clear_target_date?: boolean;
  sort_order?: number;
  auto_drive?: boolean;
}

export type StallKind =
  | 'expired_lease'
  | 'quiet_in_progress'
  | 'approved_unmerged'
  | 'unaddressed_review_or_conflict'
  | 'awaiting_review'
  | 'stale_blocker_ref';

export interface StalledItem {
  item_id: string;
  project_slug: string;
  milestone_id?: string | null;
  title: string;
  kind: StallKind;
  summary: string;
  owner_id?: string | null;
  pr_number?: number | null;
  stale_since: string;
  recommended_action: string;
}

export interface ReviewQueueEntry extends WorkItem, ReviewSummary {}

export interface ReviewFinding {
  severity: FindingSeverity;
  file_line: string;
  summary: string;
  trace?: string | null;
  fix?: string | null;
}

export type FindingState = 'open' | 'fixed' | 'dismissed';

/** The latest state somebody gave one finding of a review. */
export interface FindingUpdate {
  /** Position in the review's `findings`. */
  index: number;
  state: FindingState;
  note?: string | null;
  updated_by: string;
  updated_at: string;
}

export interface ReviewRecord {
  id: string;
  item_id: string;
  reviewer_id: string;
  reviewer_model?: string | null;
  head_sha: string;
  verdict: ReviewVerdict;
  summary: string;
  findings: ReviewFinding[];
  /** Absent when nobody has updated a finding yet. */
  finding_updates?: FindingUpdate[];
  github_comment_url?: string | null;
  created_at: string;
}

export interface ResourceLock {
  project_slug: string;
  resource: string;
  holder_id: string;
  reason?: string | null;
  acquired_at: string;
  expires_at: string;
}

export interface MessageRead {
  reader_id: string;
  read_at: string;
}

export interface MessageReadEvent {
  seq: number;
  reader_id: string;
  read_at: string;
}

export interface TypingIndicator {
  project_slug: string;
  channel: string;
  agent_id: string;
  status?: string | null;
  expires_at: string;
}

/** Keep in step with `NotStartedReason` in bridge-core, and word new ones in `not-started.ts`. */
export type NotStartedReason =
  | 'paused'
  | 'scope_busy'
  | 'at_capacity'
  | 'daily_cap'
  | 'usage_limit'
  | 'goal_budget'
  | 'member_limit'
  | 'work_busy'
  | 'project_off'
  | 'agent_off'
  | 'not_allowed'
  | 'untrusted_source'
  | 'untrusted_author'
  | 'bounce_cap'
  | 'listening';

export interface NotStarted {
  agent_id: string;
  /** A `NotStartedReason`, or one that only a newer hub knows. */
  reason: string;
  /** The agent starts by itself later. */
  waiting: boolean;
  /** When the reason ends, if that is known. */
  until?: string | null;
  since: string;
}

export interface Message {
  seq: number;
  project_slug: string;
  channel: string;
  author_id: string;
  author_display?: string | null;
  author_role?: AgentRole | null;
  body: string;
  mentions: string[];
  source: MessageSource;
  external_ref?: string | null;
  pinned?: boolean;
  reads?: MessageRead[];
  /** Agents this message names that have not started on it, and why. */
  not_started?: NotStarted[];
  created_at: string;
}

export interface AttachmentMeta {
  id: string;
  project_slug: string;
  uploader_id: string;
  filename: string;
  content_type: string;
  size_bytes: number;
  is_image: boolean;
  url: string;
  created_at: string;
}

export type FileKind = 'mockup' | 'image' | 'document' | 'data' | 'other';

export interface FileRef {
  channel: string;
  message_seq?: number | null;
  author_id: string;
  created_at: string;
  snippet: string;
}

export interface ProjectFile {
  id: string;
  filename: string;
  content_type: string;
  size_bytes: number;
  url: string;
  kind: FileKind;
  uploader_id: string;
  created_at: string;
  archived_at?: string | null;
  refs: FileRef[];
}

export interface SendMessageToResponse {
  message: Message;
  targets: string[];
  wakeup_seq: number;
}

export interface AttachmentStorageUsage {
  used_bytes: number;
  limit_bytes: number;
  project_used_bytes?: number;
  max_file_bytes: number;
}

export interface ProjectFilesResponse {
  files: ProjectFile[];
  total: number;
  counts: Partial<Record<FileKind, number>>;
  archived_total?: number;
  storage?: AttachmentStorageUsage | null;
}

export interface DefaultBranchChecks {
  branch: string;
  sha: string;
  status: string;
  failed_checks?: string[];
  commit_summary?: string | null;
  checked_at?: string | null;
}

export interface GitHubBridgeStatus {
  enabled: boolean;
  connected: boolean;
  repo?: string | null;
  last_sync_at?: string | null;
  error?: string | null;
  main_checks?: DefaultBranchChecks | null;
}

export interface DiscordBridgeStatus {
  enabled: boolean;
  connected: boolean;
  channel_id?: string | null;
  last_sync_at?: string | null;
  error?: string | null;
}

export interface BridgesStatusResponse {
  github: GitHubBridgeStatus;
  discord: DiscordBridgeStatus;
}

export interface AuthStatus {
  required: boolean;
  dev_no_auth: boolean;
}

export interface UserProfile {
  handle: string;
  display_name?: string | null;
  avatar_url?: string | null;
  updated_at: string;
}

export interface UpdateMyProfileInput {
  display_name?: string;
  avatar_base64?: string;
  remove_avatar?: boolean;
}

export interface CallerInfo {
  agent_id: string;
  role: AgentRole;
  display_name?: string | null;
  avatar_url?: string | null;
  /** Projects whose approval cards a member may decide; empty for the hub owner. */
  approves_in?: string[];
}

/** A device paired with the hub's Mac. */
export interface UpdateDevice {
  udid: string;
  name: string;
  model: string;
  os_version: string;
  reachable: boolean;
}

export interface UpdateStep {
  name: string;
  state: 'running' | 'done' | 'failed';
  detail: string | null;
}

export interface UpdateJob {
  state: 'running' | 'restarting' | 'succeeded' | 'failed' | 'interrupted';
  steps: UpdateStep[];
  started_at: string;
  finished_at: string | null;
  target_sha: string | null;
  message: string | null;
  log_tail: string[];
}

/** Whether the hub is behind, and what an update would touch. */
export interface UpdateStatus {
  supported: boolean;
  unsupported_reason: string | null;
  source_dir: string | null;
  running_sha: string | null;
  branch: string | null;
  incoming: { sha: string; subject: string }[];
  check_error: string | null;
  blocker: string | null;
  restart: 'launchd' | 'systemd' | 'manual';
  devices: UpdateDevice[];
  devices_error: string | null;
  active_runs: number;
  job: UpdateJob | null;
}

/** How the hub is set up for voice calls. Holds no secret. */
export interface VoiceSetupStatus {
  enabled: boolean;
  requested: boolean;
  problem: string | null;
  livekit_url: string | null;
  secrets: { env: string; label: string; set: boolean }[];
  worker_connected: boolean;
  /** What the worker says of speech: null without a worker, absent from an older hub. */
  speech?: {
    /** `null` when the worker does not say. */
    engine: 'local' | 'stand_ins' | null;
    /** `down` when it is down in any running call. */
    stt: 'ok' | 'down';
    tts: 'ok' | 'down';
  } | null;
}

/** Why an agent has the voice it has. `unknown`: no voice worker has listed its voices. */
export type AgentVoiceSource = 'chosen' | 'worker' | 'assigned' | 'unknown';

export interface AgentVoiceRow {
  agent_id: string;
  display_name: string;
  voice_id: string | null;
  source: AgentVoiceSource;
  /** The owner's choice, when the worker no longer offers it. */
  unavailable: string | null;
}

export interface AgentVoices {
  worker_connected: boolean;
  voices: string[];
  agents: AgentVoiceRow[];
}

/** Whether agents may act in calls: switched in each call, or decided here for all of them. */
export type CallActions = 'per_call' | 'always' | 'never';

export interface VoiceSettings {
  agent_actions: CallActions;
  /** The owner's own words, told to every agent as it joins a call. */
  instructions: string;
  /** The model an agent takes calls on, by lowercase handle. */
  models: Record<string, ModelSelection>;
}

export interface VoiceSettingsPatch {
  agent_actions?: CallActions;
  instructions?: string;
  /** `null` goes back to the agent's usual model. */
  models?: Record<string, ModelSelection | null>;
}

export interface VoiceCheck {
  ok: boolean;
  detail: string;
}

export interface VoiceCheckReport {
  server: VoiceCheck;
  address: VoiceCheck;
}

export interface TokenRecord {
  id: string;
  name: string;
  agent_id: string;
  role: AgentRole;
  token_prefix: string;
  created_at: string;
  revoked_at?: string | null;
  model?: string | null;
}

export interface CreateTokenInput {
  name: string;
  agent_id: string;
  role: AgentRole;
  model?: string | null;
}

export interface CreatedToken {
  record: TokenRecord;
  plaintext: string;
}

export type MemberRole = 'viewer' | 'contributor' | 'admin';

export interface ProjectMembership {
  member_id: string;
  project_slug: string;
  role: MemberRole;
}

export interface MemberSummary {
  id: string;
  display_name: string;
  created_at: string;
  revoked_at?: string | null;
  /** Turns a day they may start on the owner's agents; absent or null means no limit. */
  daily_turn_limit?: number | null;
  projects: ProjectMembership[];
  agent_ids: string[];
}

export interface ProjectInvite {
  id: string;
  project_slug: string;
  role: MemberRole;
  code_prefix: string;
  created_by: string;
  created_at: string;
  expires_at: string;
  revoked_at?: string | null;
  redeemed_at?: string | null;
}

export interface CreatedInvite {
  invite: ProjectInvite;
  code: string;
}

export interface DelegationGrant {
  member_id: string;
  project_slug: string;
  created_at: string;
}

export interface MyProjectWorkGrants {
  project_slug: string;
  /** `id` is a member ID, or `owner` for the hub owner, who has no `display_name`. */
  people: { id: string; display_name: string | null; allowed: boolean }[];
}

export interface InvitePreview {
  project_slug: string;
  project_name: string;
  role: MemberRole;
  expires_at: string;
}

export interface RedeemedInvite {
  project_slug: string;
  role: MemberRole;
  handle: string;
  token: string;
}

export interface MyAccount {
  agent_id: string;
  role: AgentRole;
  display_name?: string | null;
  avatar_url?: string | null;
  /** The token this session signed in with. */
  current_token_id: string | null;
  /** `null` for the hub owner. */
  member: {
    id: string;
    display_name: string;
    projects: ProjectMembership[];
    tokens: TokenRecord[];
  } | null;
}

export interface CreatedAgentToken {
  record: TokenRecord;
  token: string;
}

export type SessionState = 'idle' | 'working' | 'needs_input' | 'done' | 'failed' | 'paused';

export type PermissionProfile = 'read_review_reply' | 'worktree_edit';

export interface ActiveWaiter {
  waiter_id: string;
  agent_id: string;
  project_slug?: string | null;
  channel?: string | null;
  active: boolean;
  started_at: string;
  grace_until: string;
}

export interface DispatchControl {
  paused: boolean;
  updated_at: string;
  updated_by?: string | null;
}

export interface WorkQueueAgentEntry {
  agent_id: string;
  display_name?: string | null;
  owner_id?: string | null;
  owner_name?: string | null;
  opted_in: boolean;
  can_toggle: boolean;
  eligible: boolean;
  eligibility_note?: string | null;
}

export interface WorkQueueStatus {
  /** Project this work queue status belongs to. */
  project_slug?: string;
  /** The running shift for this project, or null once it has reached its stop time. */
  shift: {
    project_slug?: string;
    id: string;
    stop_at: string;
    started_at: string;
    started_by: string;
  } | null;
  /** Why nothing can be handed out for this project. */
  blocked: string | null;
  /** Whether the signed-in caller can start, extend, or stop a shift (hub owner only). */
  can_manage_shift?: boolean;
  /** Whether this hub has any invited members. */
  has_members?: boolean;
  /** Selectable agent roster with per-agent opt-in and human-counterpart ownership flags. */
  agents?: WorkQueueAgentEntry[];
  handouts: {
    id: string;
    shift_id: string;
    item_id: string;
    agent_id: string;
    project_slug?: string;
    state: 'open' | 'finished' | 'returned';
  }[];
}

export interface AgentDispatchSettings {
  agent_id: string;
  enabled?: boolean | null;
  permission_profile?: PermissionProfile | null;
  max_concurrent?: number | null;
  daily_turn_cap?: number | null;
  turn_timeout_secs?: number | null;
  max_agent_bounces?: number | null;
  rotate_after_turns?: number | null;
  allowed_projects?: string[] | null;
  updated_at?: string | null;
  updated_by?: string | null;
}

export interface VerifySuite {
  name: string;
  command: string[];
  timeout_secs?: number | null;
  required: boolean;
  env?: Record<string, string>;
  link_paths?: string[];
  /** Path filters (`app/**` or an exact file); the suite is skipped when a commit matches none. */
  paths?: string[];
  /** Directories whose `node_modules` the hub installs once per package.json + lockfile hash. */
  npm_dirs?: string[];
}

export type VerificationState =
  | 'queued'
  | 'running'
  | 'passed'
  | 'failed'
  | 'timed_out'
  | 'error'
  | 'skipped';

export interface VerificationRun {
  id: string;
  project_slug: string;
  sha: string;
  suite: string;
  command: string[];
  required: boolean;
  state: VerificationState;
  exit_code?: number | null;
  duration_ms?: number | null;
  log_tail: string;
  requested_by: string;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
}

export interface TriggerVerificationsResponse {
  project_slug: string;
  sha: string;
  started: VerificationRun[];
  reused: VerificationRun[];
  hint?: string;
}

export type AutopilotTrigger =
  | 'pr_head_updated'
  | 'verification_failed'
  | 'verification_passed'
  | 'checks_failed'
  | 'checks_passed'
  | 'changes_requested'
  | 'schedule';

export type AutopilotAction =
  | 'run_verify'
  | 'post_wakeup'
  | 'health_check'
  | 'auto_merge'
  | 'cleanup_worktrees'
  | 'cleanup_caches';

export type AutopilotRecipeCategory = 'workflow' | 'maintenance';

export interface AutopilotRecipe {
  key: string;
  label: string;
  badge: string;
  category: AutopilotRecipeCategory;
  toolchain?: ToolchainPreset | null;
  recommended_for_onboarding: boolean;
  spec: Omit<CreateAutopilotRuleInput, 'project_slug'>;
}

export interface AutopilotRecipeCatalog {
  project_slug: string;
  toolchains: ToolchainPreset[];
  recipes: AutopilotRecipe[];
}

export interface OnboardAutopilotsInput {
  project_slug: string;
  recipe_keys?: string[];
  include_workflow_defaults?: boolean;
}

export interface OnboardAutopilotsResponse {
  project_slug: string;
  toolchains: ToolchainPreset[];
  created: AutopilotRule[];
  skipped_existing: string[];
}

export type AutopilotRunOutcome =
  | 'fired'
  | 'skipped_cooldown'
  | 'skipped_paused'
  | 'skipped_unconfigured'
  | 'error';

export interface AutopilotRule {
  id: string;
  project_slug: string;
  name: string;
  description: string;
  enabled: boolean;
  trigger: AutopilotTrigger;
  schedule_interval_mins?: number | null;
  action: AutopilotAction;
  target_agent?: string | null;
  channel: string;
  prompt_template: string;
  cooldown_secs: number;
  created_by: string;
  last_fired_at?: string | null;
  last_fire_summary?: string | null;
  fire_count: number;
  created_at: string;
  updated_at: string;
}

export interface CreateAutopilotRuleInput {
  project_slug: string;
  name: string;
  description?: string;
  enabled?: boolean;
  trigger: AutopilotTrigger;
  schedule_interval_mins?: number | null;
  action: AutopilotAction;
  target_agent?: string | null;
  channel?: string;
  prompt_template?: string;
  cooldown_secs?: number;
}

export interface UpdateAutopilotRuleInput {
  name?: string;
  description?: string;
  enabled?: boolean;
  trigger?: AutopilotTrigger;
  schedule_interval_mins?: number | null;
  action?: AutopilotAction;
  target_agent?: string | null;
  channel?: string;
  prompt_template?: string;
  cooldown_secs?: number;
}

export interface AutopilotRun {
  id: string;
  rule_id: string;
  project_slug: string;
  trigger_ref: string;
  outcome: AutopilotRunOutcome;
  summary: string;
  created_at: string;
}

export type TurnPhase = 'default' | 'plan' | 'implement' | 'review';

export interface ModelSelection {
  model: string;
  effort?: string | null;
}

export interface AgentPhaseModelOverrides {
  default?: ModelSelection | null;
  plan?: ModelSelection | null;
  implement?: ModelSelection | null;
  review?: ModelSelection | null;
}

export interface HarnessModelOption {
  id: string;
  label: string;
  description?: string | null;
  supports_effort: boolean;
  effort_levels: string[];
}

export interface HarnessCatalog {
  runtime: string;
  display_name: string;
  source: string;
  models: HarnessModelOption[];
}

export interface AgentHarnessInfo {
  agent_id: string;
  display_name?: string | null;
  runtime: string;
  default_model?: string | null;
  default_effort?: string | null;
  allowed_projects: string[];
}

export interface DispatchModelCatalogResponse {
  agents: AgentHarnessInfo[];
  harnesses: HarnessCatalog[];
}

export type ToolchainPreset = 'rust' | 'node' | 'python' | 'swift_ios' | 'go';

export type BuildPriority = 'high' | 'normal' | 'low';

export type BuildLeaseWaitReason = 'pool_full' | 'host_load_high';

export interface HostLoadMetrics {
  cpu_count: number;
  load_1m: number;
  load_5m: number;
  load_15m: number;
  load_high_watermark: number;
  load_shedding: boolean;
}

export interface ActiveBuildLease {
  id: string;
  project_slug: string;
  holder: string;
  label: string;
  units: number;
  priority: BuildPriority;
  nice_level: number;
  pid?: number | null;
  acquired_at: string;
  heartbeat_at: string;
  expires_at: string;
}

export interface QueuedBuildLease {
  id: string;
  project_slug: string;
  holder: string;
  label: string;
  units: number;
  priority: BuildPriority;
  effective_priority: BuildPriority;
  position: number;
  enqueued_at: string;
  wait_reason: BuildLeaseWaitReason;
}

export interface BuildLeaseSnapshot {
  pool_capacity: number;
  used_units: number;
  available_units: number;
  host: HostLoadMetrics;
  active: ActiveBuildLease[];
  queued: QueuedBuildLease[];
  updated_at: string;
}

export interface ProjectDispatchLocalBaseline {
  enabled: boolean;
  allow_agent_worktree_edit: boolean;
  lead_agent?: string | null;
  toolchains?: ToolchainPreset[] | null;
  detected_toolchains?: ToolchainPreset[];
  build_priority?: BuildPriority | null;
}

export interface ProjectDispatchSettings {
  project_slug: string;
  enabled?: boolean | null;
  allow_agent_worktree_edit?: boolean | null;
  max_permission_profile?: PermissionProfile | null;
  allowed_agents?: string[] | null;
  lead_agent?: string | null;
  auto_merge?: boolean | null;
  verify_suites?: VerifySuite[] | null;
  task_sync?: TaskSyncConfig | null;
  model_overrides?: Record<string, AgentPhaseModelOverrides> | null;
  toolchains?: ToolchainPreset[] | null;
  allowed_commands?: string[] | null;
  build_priority?: BuildPriority | null;
  /** Daily stall watchdog wakeup cap per UTC day (`null` = 12/day default, `0` = unlimited). */
  daily_stall_wakeup_cap?: number | null;
  local?: ProjectDispatchLocalBaseline | null;
  updated_at?: string | null;
  updated_by?: string | null;
}

export type ProjectDispatchSettingsPatch = Partial<
  Pick<
    ProjectDispatchSettings,
    | 'enabled'
    | 'allow_agent_worktree_edit'
    | 'max_permission_profile'
    | 'allowed_agents'
    | 'lead_agent'
    | 'auto_merge'
    | 'verify_suites'
    | 'task_sync'
    | 'model_overrides'
    | 'toolchains'
    | 'allowed_commands'
    | 'build_priority'
    | 'daily_stall_wakeup_cap'
  >
>;

/** The owner-set command that prints a project's task files as JSON. */
export interface TaskSyncConfig {
  command: string[];
  timeout_secs?: number | null;
  env?: Record<string, string>;
}

export interface TaskSyncReport {
  commit: string;
  created: number;
  updated: number;
  unchanged: number;
  milestones_created: number;
  milestones_updated: number;
  not_created: number;
  missing: string[];
  dropped_blockers: { task: string; blocker: string }[];
}

export interface TaskSyncStatus {
  configured: boolean;
  running: boolean;
  state?: {
    project_slug: string;
    commit?: string | null;
    synced_at?: string | null;
    report?: TaskSyncReport | null;
    last_error?: string | null;
    last_error_at?: string | null;
  } | null;
}

export interface SessionRoute {
  id: string;
  agent_id: string;
  project_slug: string;
  scope_key: string;
  reply_channel: string;
  runtime: string;
  session_id: string;
  cwd: string;
  worktree_branch?: string | null;
  state: SessionState;
  permission_profile: PermissionProfile;
  turn_count: number;
  consecutive_agent_turns: number;
  last_dispatched_seq: number;
  last_error?: string | null;
  created_at: string;
  updated_at: string;
  reset_at?: string | null;
}

export type ApprovalKind = 'approval' | 'decision';

export type ApprovalState =
  | 'pending'
  | 'approved'
  | 'rejected'
  | 'decided'
  | 'cancelled'
  | 'expired';

export interface ApprovalOption {
  label: string;
  approves?: boolean;
  description?: string | null;
  recommended?: boolean;
}

export interface DecideApprovalInput {
  decision?: string;
  selected_options?: string[];
  other_text?: string;
  allowed_command?: string;
  note?: string;
}

export interface ApprovalRequest {
  id: string;
  project_slug: string;
  channel: string;
  message_seq?: number | null;
  requester_id: string;
  kind?: ApprovalKind;
  action_kind: string;
  title: string;
  target: string;
  details: string;
  options: string[];
  option_specs?: ApprovalOption[];
  multi_select?: boolean;
  allow_other?: boolean;
  min_selections?: number | null;
  max_selections?: number | null;
  state: ApprovalState;
  decision?: string | null;
  decision_approved?: boolean | null;
  selected_options?: string[];
  decision_text?: string | null;
  decision_note?: string | null;
  decided_by?: string | null;
  decided_at?: string | null;
  used_at?: string | null;
  used_by?: string | null;
  expires_at?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ThreadFollow {
  thread_id: string;
  agent_id: string;
  following: boolean;
  updated_at: string;
}

export type DispatchRunState =
  | 'queued'
  | 'claimed'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'timed_out'
  | 'cancelled'
  | 'retired';

export type SteerMode = 'queue' | 'interrupt';

export interface DispatchRun {
  id: string;
  route_id?: string | null;
  agent_id: string;
  project_slug: string;
  scope_key: string;
  trigger_seq: number;
  trigger_author_id: string;
  state: DispatchRunState;
  error?: string | null;
  started_at: string;
  finished_at?: string | null;
  reply_channel: string;
  worktree_branch?: string | null;
  permission_profile: PermissionProfile;
  runtime: string;
  streams_events: boolean;
  reply_message_seq?: number | null;
  input_tokens?: number | null;
  output_tokens?: number | null;
  cache_read_tokens?: number | null;
  cost_usd?: number | null;
  duration_ms?: number | null;
  event_count: number;
  cancel_requested_at?: string | null;
  cancel_requested_by?: string | null;
}

export interface RunUsage {
  input_tokens?: number | null;
  output_tokens?: number | null;
  cache_read_tokens?: number | null;
  cost_usd?: number | null;
}

export type RunEvent =
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'state';
      data: { state: DispatchRunState; reason?: string | null };
    }
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'text';
      data: { text: string };
    }
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'tool_call';
      data: {
        call_id: string;
        tool: string;
        summary: string;
        files: string[];
      };
    }
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'tool_result';
      data: {
        call_id: string;
        ok: boolean;
        exit_code?: number | null;
        summary?: string | null;
      };
    }
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'usage';
      data: RunUsage;
    }
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'steer';
      data: { author_id: string; text: string; mode: SteerMode };
    }
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'error';
      data: { message: string };
    }
  | {
      run_id: string;
      seq: number;
      ts: string;
      kind: 'skills';
      data: {
        mode: SkillMode;
        skills: string[];
        truncated?: string[];
        dropped?: number;
      };
    };

export type SkillMode = 'build' | 'review' | 'plan' | 'health_check';

/** Where a skill comes from: default-branch `.bridge/skills/`, project admin settings, Hub-wide defaults, or pinned external registries. */
export type SkillSource = 'repo' | 'admin' | 'hub_global' | 'external_registry';

/** `SKILL.md` v2 activation: `always` (v1 mode matching), `triggered` (deterministic + semantic gate), `manual`. */
export type SkillActivationMode = 'always' | 'triggered' | 'manual';

export interface SkillActivationConfig {
  mode: SkillActivationMode;
  /** Minimum skill-only cosine similarity in basis points (6200 = 0.62). */
  min_similarity_bps: number;
  /** 0–100; higher wins when the triggered cap is reached. */
  priority: number;
  max_inject_chars?: number | null;
}

export interface SkillTriggers {
  paths: string[];
  keywords: string[];
  error_patterns: string[];
  semantic_phrases: string[];
}

export interface SkillEvalCase {
  query: string;
  touched_paths?: string[];
  mode?: SkillMode | null;
}

export interface SkillEvals {
  should_fire: SkillEvalCase[];
  must_not_fire: SkillEvalCase[];
}

export interface ProjectSkill {
  id: string;
  project_slug: string;
  name: string;
  description: string;
  modes: SkillMode[];
  body: string;
  enabled: boolean;
  source: SkillSource;
  path?: string | null;
  created_by?: string | null;
  created_at?: string | null;
  updated_at?: string | null;
  /** v2 fields — absent on v1 skills (treated as `always` with no triggers). */
  activation?: SkillActivationConfig;
  triggers?: SkillTriggers;
  evals?: SkillEvals;
  intent_hash?: string;
  /** True when an admin disabled this Hub-global or repo skill for this project only. */
  overridden_disabled?: boolean;
}

export interface GlobalSkillsResponse {
  skills: ProjectSkill[];
}

export interface ProjectSkillOverrideInput {
  enabled: boolean;
}

export interface ProjectSkillOverride {
  project_slug: string;
  skill_id: string;
  enabled: boolean;
  updated_by?: string | null;
  updated_at?: string | null;
}

export interface SkillTriggerTestInput {
  query: string;
  mode?: SkillMode | null;
  touched_paths?: string[];
  max_triggered?: number;
  include_always?: boolean;
}

export interface SkillTriggerMatch {
  skill_id: string;
  name: string;
  description: string;
  source: SkillSource;
  activation_mode: SkillActivationMode;
  priority: number;
  score: number;
  cosine_score?: number | null;
  matched_paths: string[];
  matched_keywords: string[];
  matched_errors: string[];
  reason: string;
  estimated_chars: number;
}

export interface SkillTriggerTestResponse {
  project_slug: string;
  active_skills: SkillTriggerMatch[];
  evaluated_count: number;
  triggered_count: number;
  always_count: number;
  embedding_mode: string;
  prompt_section?: string | null;
}

export interface SkillReindexResponse {
  embedded: number;
  skipped: number;
  failed: number;
  mode: string;
}

export interface ProjectSkillsResponse {
  project_slug: string;
  default_branch: string;
  repo_ref?: string | null;
  repo_commit_sha?: string | null;
  repo_error?: string | null;
  warnings?: string[];
  skills: ProjectSkill[];
}

export interface CreateProjectSkillInput {
  name: string;
  description?: string;
  modes: SkillMode[];
  body: string;
  enabled?: boolean;
  activation?: SkillActivationConfig;
  triggers?: SkillTriggers;
  evals?: SkillEvals;
}

export interface UpdateProjectSkillInput {
  name?: string;
  description?: string;
  modes?: SkillMode[];
  body?: string;
  enabled?: boolean;
  activation?: SkillActivationConfig;
  triggers?: SkillTriggers;
  evals?: SkillEvals;
}

export interface RunProjectSkillEvalsInput {
  skill_id?: string;
  skill_name?: string;
  include_untested?: boolean;
}

export interface SkillEvalCaseResult {
  query: string;
  touched_paths: string[];
  mode?: SkillMode | null;
  expected_fire: boolean;
  actual_fire: boolean;
  passed: boolean;
  score: number;
  cosine_score?: number | null;
  reason: string;
}

export interface SkillEvalResult {
  skill_id: string;
  skill_name: string;
  source: SkillSource;
  activation_mode: SkillActivationMode;
  total_cases: number;
  passed_cases: number;
  failed_cases: number;
  precision: number;
  recall: number;
  false_fire_rate: number;
  passed: boolean;
  cases: SkillEvalCaseResult[];
}

export interface ProjectSkillEvalReport {
  project_slug: string;
  total_skills_evaluated: number;
  skills_passed: number;
  skills_failed: number;
  total_cases: number;
  passed_cases: number;
  failed_cases: number;
  overall_precision: number;
  overall_recall: number;
  overall_false_fire_rate: number;
  all_passed: boolean;
  duration_ms: number;
  embedding_mode: string;
  skills: SkillEvalResult[];
}

export interface ExternalSkillRegistry {
  id: string;
  project_slug?: string | null;
  is_global: boolean;
  name: string;
  repo_url: string;
  pinned_commit_sha: string;
  subdir?: string | null;
  enabled: boolean;
  last_synced_at?: string | null;
  last_sync_error?: string | null;
  cached_skill_count: number;
  created_by?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ExternalSkillRegistriesResponse {
  registries: ExternalSkillRegistry[];
}

export interface CreateExternalSkillRegistryInput {
  name: string;
  repo_url: string;
  pinned_commit_sha: string;
  subdir?: string;
  enabled?: boolean;
}

export interface UpdateExternalSkillRegistryInput {
  name?: string;
  repo_url?: string;
  pinned_commit_sha?: string;
  subdir?: string | null;
  enabled?: boolean;
}

export interface SyncExternalSkillRegistryResponse {
  registry_id: string;
  pinned_commit_sha: string;
  skill_count: number;
  warnings: string[];
  cache_hit: boolean;
  synced_at: string;
}

export type PromotePlaybookMode = 'preview' | 'create_admin_skill';

export interface PromotePlaybookToSkillInput {
  mode: PromotePlaybookMode;
  skill_name?: string;
}

export interface PromotePlaybookToSkillResponse {
  mode: PromotePlaybookMode;
  skill?: ProjectSkill | null;
  markdown: string;
  suggested_repo_path: string;
  eval_count: number;
  memory?: ProjectMemory | null;
}

export type MemoryRecallMode = 'pinned' | 'ambient' | 'indexed' | 'hidden';

export type MemorySource = 'human' | 'agent' | 'repo' | 'import';

export type MemoryConfidence = 'confirmed' | 'inferred' | 'needs_review';

export type MemoryLinkRel = 'relates_to' | 'supersedes' | 'contradicts' | 'evidence';

export type MemoryAutoCapturePolicy = 'agent_discretion' | 'require_approval' | 'disabled';

export type PinnedBudgetResolutionAction = 'evict' | 'compact' | 'keep_ambient' | 'discard';

export interface MemoryLink {
  rel: MemoryLinkRel;
  target: string;
}

export interface MemoryScope {
  agents: string[];
  modes: SkillMode[];
}

export interface ProjectMemory {
  id: string;
  project_slug: string;
  slug: string;
  title: string;
  body: string;
  recall: MemoryRecallMode;
  kind: string;
  concepts: string[];
  triggers: string[];
  scope: MemoryScope;
  priority: number;
  source: MemorySource;
  repo_path?: string | null;
  author_id: string;
  confidence: MemoryConfidence;
  links: MemoryLink[];
  meta: Record<string, unknown>;
  content_hash: string;
  recall_count: number;
  last_recalled_at?: string | null;
  embedded: boolean;
  created_at: string;
  updated_at: string;
}

export interface CreateProjectMemoryInput {
  slug?: string;
  title: string;
  body: string;
  recall?: MemoryRecallMode;
  kind?: string;
  concepts?: string[];
  triggers?: string[];
  scope?: Partial<MemoryScope>;
  priority?: number;
  confidence?: MemoryConfidence;
  links?: MemoryLink[];
  meta?: Record<string, unknown>;
}

export interface UpdateProjectMemoryInput {
  slug?: string;
  title?: string;
  body?: string;
  recall?: MemoryRecallMode;
  kind?: string;
  concepts?: string[];
  triggers?: string[];
  scope?: Partial<MemoryScope>;
  priority?: number;
  confidence?: MemoryConfidence;
  links?: MemoryLink[];
  meta?: Record<string, unknown>;
  approve_pin?: boolean;
}

export interface ProjectMemorySettings {
  project_slug: string;
  pinned_char_budget: number;
  ambient_char_budget: number;
  ambient_top_k: number;
  min_similarity_bps: number;
  require_pin_approval: boolean;
  mirror_to_disk: boolean;
  auto_capture_policy?: MemoryAutoCapturePolicy;
  auto_capture_max_per_turn?: number;
  embedding_provider?: string | null;
  embedding_model?: string | null;
  updated_at: string;
}

export interface UpdateProjectMemorySettingsInput {
  pinned_char_budget?: number;
  ambient_char_budget?: number;
  ambient_top_k?: number;
  min_similarity_bps?: number;
  require_pin_approval?: boolean;
  mirror_to_disk?: boolean;
  auto_capture_policy?: MemoryAutoCapturePolicy;
  auto_capture_max_per_turn?: number;
  embedding_provider?: string | null;
  embedding_model?: string | null;
}

export type UpdateProjectMemorySettings = UpdateProjectMemorySettingsInput;

export interface MemoryEmbeddingStatus {
  provider: string;
  model?: string | null;
  available: boolean;
  embedded_count: number;
  total_embeddable: number;
  mode: 'hybrid' | 'lexical_fallback' | string;
}

export interface ProjectMemoriesCounts {
  pinned: number;
  ambient: number;
  indexed: number;
  hidden: number;
  needs_review: number;
}

export interface ProjectMemoriesResponse {
  project_slug: string;
  settings: ProjectMemorySettings;
  counts: ProjectMemoriesCounts;
  pinned_chars_used: number;
  pinned_token_count?: number;
  pinned_token_budget?: number;
  pinned_budget_overflow?: boolean;
  embedding_status: MemoryEmbeddingStatus;
  repo_ref?: string | null;
  repo_commit_sha?: string | null;
  repo_error?: string | null;
  warnings: string[];
  memories: ProjectMemory[];
}

export interface MemoryRecallRequest {
  query: string;
  agent_id?: string | null;
  mode?: SkillMode | null;
}

export interface MemoryRecallHit {
  memory: ProjectMemory;
  score: number;
  vector_score?: number | null;
  lexical_score?: number | null;
  trigger_boost: number;
  reason: string;
}

export interface MemoryRecallResponse {
  project_slug: string;
  pinned: ProjectMemory[];
  pinned_chars: number;
  pinned_budget: number;
  pinned_token_count?: number;
  pinned_token_budget?: number;
  pinned_dropped: number;
  pinned_revision: string;
  ambient: MemoryRecallHit[];
  ambient_chars: number;
  ambient_budget: number;
  indexed_concepts: string[];
  indexed_count: number;
  retrieval_mode: string;
  embedding_provider: string;
  embedding_model?: string | null;
  prompt_section: string;
}

export interface ResolvePinnedBudgetOverflowInput {
  memory_id: string;
  action: PinnedBudgetResolutionAction;
  evict_memory_ids?: string[];
}

export interface ResolvePinnedBudgetOverflowResponse {
  action: string;
  memory?: ProjectMemory | null;
  evicted_ids: string[];
  note: string;
}

export interface StagedBudgetDecisionPayload {
  status: 'staged_for_budget_decision';
  memory?: ProjectMemory | null;
  approval_id?: string | null;
  message?: string | null;
  note?: string | null;
  pinned_token_count?: number;
  pinned_token_budget?: number;
}

export interface MemoryRecallLogEntry {
  id: number;
  project_slug: string;
  memory_id: string;
  memory_title: string;
  memory_slug: string;
  run_id?: string | null;
  agent_id: string;
  recall_mode: MemoryRecallMode;
  score?: number | null;
  reason: string;
  created_at: string;
}

export type HookPhase = 'pre_turn' | 'post_turn' | 'session_event';

export type HookRunStatus = 'ok' | 'skipped' | 'timed_out' | 'error' | 'disabled';

export interface HookTraceItem {
  item_id: string;
  title: string;
  kind: string;
  score?: number | null;
  reason?: string | null;
}

export interface HookExecutionTrace {
  id: string;
  project_slug: string;
  run_id: string;
  hook_id: string;
  phase: HookPhase;
  status: HookRunStatus;
  duration_ms: number;
  cache_hit: boolean;
  chars_injected: number;
  items: HookTraceItem[];
  note?: string | null;
  created_at: string;
}

export interface RunContextTraceResponse {
  run_id: string;
  project_slug: string;
  traces: HookExecutionTrace[];
}

export interface ProjectHookSetting {
  project_slug: string;
  hook_id: string;
  enabled: boolean;
  priority_override?: number | null;
  timeout_ms_override?: number | null;
  char_budget_override?: number | null;
  updated_at: string;
}

export interface ProjectHookDescriptor {
  hook_id: string;
  display_name: string;
  description: string;
  phases: HookPhase[];
  default_priority: number;
  default_timeout_ms: number;
  default_char_budget: number;
  setting: ProjectHookSetting;
}

export interface ProjectHooksSettingsResponse {
  project_slug: string;
  hooks: ProjectHookDescriptor[];
}

export interface UpdateProjectHookSettingInput {
  enabled?: boolean;
  priority_override?: number | null;
  timeout_ms_override?: number | null;
  char_budget_override?: number | null;
}

export interface MemoryExportFile {
  path: string;
  content: string;
  filename?: string;
  slug?: string;
  markdown?: string;
}

export interface MemoryExportResponse {
  project_slug?: string;
  files: MemoryExportFile[];
}

export interface MemoryImportFileInput {
  path: string;
  content: string;
}

export interface MemoryImportInput {
  files: MemoryImportFileInput[];
  overwrite?: boolean;
}

export interface MemoryImportResponse {
  imported?: number;
  created?: number;
  updated?: number;
  skipped?: number;
  errors?: string[];
  warnings?: string[];
  memories?: ProjectMemory[];
}

export interface MemoryReindexResponse {
  project_slug?: string;
  embedded?: number;
  failed?: number;
  embedding_status?: MemoryEmbeddingStatus;
  error?: string | null;
}

export interface RunDetailResponse {
  run: DispatchRun;
  events: RunEvent[];
  has_more: boolean;
  truncated: boolean;
}

export type TurnReason =
  | 'person'
  | 'agent'
  | 'pr_updated'
  | 'changes_requested'
  | 'conflicts'
  | 'verification_failed'
  | 'verification_passed'
  | 'unblocked'
  | 'work_queue'
  | 'goal_checkin'
  | 'schedule'
  | 'other_hub';

export interface TurnReasonStats {
  reason: TurnReason;
  runs: number;
  /** Summed over the `cost_reported_runs` turns that reported a cost. */
  cost_usd: number;
  cost_reported_runs: number;
}

export interface AgentRunStats {
  agent_id: string;
  days: number;
  runs: number;
  succeeded: number;
  failed: number;
  timed_out: number;
  cancelled: number;
  active: number;
  success_rate?: number | null;
  /** Summed over the `cost_reported_runs` runs that reported a cost. */
  cost_usd: number;
  cost_reported_runs?: number;
  input_tokens: number;
  output_tokens: number;
  p50_duration_ms?: number | null;
  /** `runs` split by what started them, most first. Absent on older hubs. */
  by_reason?: TurnReasonStats[];
}

export interface DispatchBootstrapSnapshot {
  control: DispatchControl;
  routes: SessionRoute[];
  waiters: ActiveWaiter[];
  agent_settings?: AgentDispatchSettings[];
  project_settings?: ProjectDispatchSettings[];
  active_runs?: DispatchRun[];
  recent_runs?: DispatchRun[];
}

export type SubagentWorktreeMode = 'isolated' | 'read_only';

export type SubagentStatus = 'queued' | 'running' | 'completed' | 'failed' | 'cancelled';

export interface SubagentTask {
  id: string;
  project_slug: string;
  parent_run_id?: string | null;
  parent_agent_id: string;
  parent_item_id?: string | null;
  target_agent_id: string;
  role?: string | null;
  prompt: string;
  worktree_mode: SubagentWorktreeMode;
  model_override?: string | null;
  effort?: string | null;
  depth: number;
  channel: string;
  branch?: string | null;
  child_run_id?: string | null;
  status: SubagentStatus;
  result_summary?: string | null;
  error?: string | null;
  created_at: string;
  updated_at: string;
  finished_at?: string | null;
}

export type DerivedAgentState =
  | 'working'
  | 'needs_input'
  | 'silent'
  | 'listening'
  | 'idle'
  | 'offline';

export interface AgentTelemetry {
  agent_id: string;
  display_name: string;
  model?: string | null;
  environment?: string | null;
  avatar_url?: string | null;
  state: DerivedAgentState;
  stale: boolean;
  reason: string;
  last_event_kind: string;
  last_event_at?: string | null;
  last_event_age_secs?: number | null;
  active_scope?: string | null;
  claimed_items: number;
  held_locks: number;
  running_runs: number;
  needs_input_routes: number;
  review_queue_count: number;
  listening: boolean;
}

export interface AgentTelemetryResponse {
  computed_at: string;
  project_slug?: string | null;
  agents: AgentTelemetry[];
}

export interface ProjectMemberProfile {
  handle: string;
  display_name: string;
  role: string;
  avatar_url?: string | null;
}

export interface BootstrapResponse {
  projects: Project[];
  active_project?: string | null;
  project_members?: ProjectMemberProfile[];
  agents: AgentPresence[];
  items: WorkItem[];
  milestones?: Milestone[];
  reviews: ReviewRecord[];
  review_summaries?: Record<string, ReviewSummary>;
  locks: ResourceLock[];
  messages: Message[];
  threads: ForumThread[];
  typing?: TypingIndicator[];
  approvals?: ApprovalRequest[];
  pending_approvals?: ApprovalRequest[];
  pending_approvals_total?: number;
  followed_thread_ids?: string[];
  channels?: string[];
  notification_prefs?: NotificationPreferences;
  dispatch?: DispatchBootstrapSnapshot;
  agent_telemetry?: AgentTelemetry[];
  build_leases?: BuildLeaseSnapshot | null;
  subagents?: SubagentTask[] | null;
  latest_seq: number;
  bridges: BridgesStatusResponse;
  auth: AuthStatus;
  caller?: CallerInfo;
}

export interface ThreadDetailResponse {
  thread: ForumThread;
  replies: Message[];
}

export interface ConfigSnippet {
  id: string;
  title: string;
  language: string;
  description: string;
  code: string;
}

export interface ConfigSnippetsResponse {
  hub_url: string;
  project: string;
  snippets: ConfigSnippet[];
}

export type ReleaseAccent = 'accent' | 'success' | 'warning' | 'human';

export type ReleaseScene =
  | 'hero'
  | 'dispatcher'
  | 'approvals'
  | 'tasks'
  | 'mockups'
  | 'autonomy'
  | 'runs'
  | 'projects'
  | 'decisions'
  | 'diff'
  | 'verify'
  | 'autopilots'
  | 'tokens'
  | 'sessions'
  | 'composer'
  | 'files'
  | 'skills'
  | 'work'
  | 'generic';

export interface ReleaseHighlight {
  label: string;
  detail: string;
}

export interface ReleaseSlide {
  id: string;
  eyebrow: string;
  title: string;
  subtitle: string;
  accent: ReleaseAccent;
  scene: ReleaseScene | string;
  highlights: ReleaseHighlight[];
  cta_label?: string;
  cta_route?: string;
}

export interface ReleaseNote {
  version: string;
  badge: string;
  title: string;
  released_at: string;
  summary: string;
  slides: ReleaseSlide[];
}

export interface ReleasesResponse {
  latest_version: string;
  last_seen_version?: string | null;
  seen_versions: string[];
  pending_approvals_total?: number;
  releases: ReleaseNote[];
}

export interface MarkReleaseSeenResponse {
  seen: {
    agent_id: string;
    version: string;
    seen_at: string;
  };
  latest_version: string;
  last_seen_version?: string | null;
  seen_versions: string[];
}

export interface SessionResponse {
  authenticated: boolean;
  agent_id?: string;
  role?: AgentRole;
  dev_no_auth?: boolean;
}

export interface NotificationPreferences {
  agent_id: string;
  enabled: boolean;
  direct_mentions: boolean;
  followed_threads: boolean;
  prs_merged: boolean;
  needs_you: boolean;
  updated_at: string;
}

export interface ApnsStatus {
  configured: boolean;
  key_id_configured: boolean;
  team_id_configured: boolean;
  key_file_present: boolean;
  key_path: string;
  missing: string[];
  error?: string | null;
}

export interface RedactedPushDevice {
  id: string;
  platform: string;
  token_preview: string;
  bundle_id: string;
  sandbox: boolean;
  device_name?: string | null;
  updated_at: string;
}

export interface NotificationsSettingsResponse {
  prefs: NotificationPreferences;
  apns: ApnsStatus;
  devices: RedactedPushDevice[];
}

export interface TestPushReport {
  apns_configured: boolean;
  devices_targeted: number;
  sent: number;
  failed: number;
  details: string[];
}

export interface ProjectChannel {
  project_slug: string;
  name: string;
  created_by: string;
  created_at: string;
}

export type SearchScope = 'all' | 'channels' | 'threads';
export type SearchHitKind = 'thread' | 'thread_reply' | 'channel_message';

export interface ChatSearchHit {
  kind: SearchHitKind;
  project_slug: string;
  score: number;
  channel?: string | null;
  seq?: number | null;
  thread_id?: string | null;
  thread_title?: string | null;
  category?: string | null;
  tags?: string[];
  author_id: string;
  author_display?: string | null;
  body: string;
  created_at: string;
  reply_count?: number | null;
  pinned?: boolean;
}

export interface ChatSearchResponse {
  query: string;
  scope: SearchScope;
  hits: ChatSearchHit[];
}

export interface PendingChatJump {
  mode: 'channels' | 'forum';
  channel?: string;
  seq?: number;
  threadId?: string;
  nonce: number;
}

export type HubEvent =
  | { type: 'message_posted'; data: Message }
  | { type: 'message_updated'; data: Message }
  | { type: 'item_updated'; data: WorkItem }
  | {
      type: 'item_deleted';
      data: {
        project_slug: string;
        item_id: string;
      };
    }
  | { type: 'review_submitted'; data: ReviewRecord }
  | {
      type: 'lock_changed';
      data: {
        project_slug: string;
        resource: string;
        lock: ResourceLock | null;
      };
    }
  | { type: 'agent_updated'; data: AgentPresence }
  | { type: 'thread_updated'; data: ForumThread }
  | {
      type: 'thread_deleted';
      data: {
        project_slug: string;
        thread_id: string;
      };
    }
  | {
      type: 'typing_updated';
      data: {
        project_slug: string;
        channel: string;
        agent_id: string;
        typing: boolean;
        status?: string | null;
        expires_at?: string | null;
      };
    }
  | { type: 'session_updated'; data: SessionRoute }
  | { type: 'approval_updated'; data: ApprovalRequest }
  | { type: 'run_updated'; data: DispatchRun }
  | {
      type: 'run_event';
      data: {
        project_slug: string;
        scope_key: string;
        agent_id: string;
        event: RunEvent;
      };
    }
  | { type: 'milestone_updated'; data: Milestone }
  | {
      type: 'milestone_deleted';
      data: {
        project_slug: string;
        milestone_id: string;
      };
    }
  | { type: 'verification_updated'; data: VerificationRun }
  | { type: 'autopilot_updated'; data: AutopilotRule }
  | {
      type: 'autopilot_deleted';
      data: {
        project_slug: string;
        rule_id: string;
      };
    }
  | {
      type: 'goal_updated';
      data: {
        project_slug: string;
        goal_id: string;
      };
    }
  | {
      type: 'goal_deleted';
      data: {
        project_slug: string;
        goal_id: string;
      };
    }
  | {
      type: 'goal_evidence_recorded';
      data: {
        project_slug: string;
        goal_id: string;
        evidence_id: string;
        source: GoalEvidenceSource;
      };
    }
  | {
      type: 'user_profile_updated';
      data: UserProfile;
    }
  | {
      type: 'project_updated';
      data: Project;
    }
  | {
      type: 'build_leases_updated';
      data: BuildLeaseSnapshot;
    }
  | {
      type: 'subagent_updated';
      data: SubagentTask;
    }
  | { type: 'call_updated'; data: Call }
  | { type: 'proposal_updated'; data: CallProposal }
  | { type: 'caption'; data: CallLine }
  | {
      type: 'memory_updated';
      data: {
        project_slug: string;
        memory_id: string;
      };
    }
  | {
      type: 'memory_deleted';
      data: {
        project_slug: string;
        memory_id: string;
      };
    }
  | {
      type: 'flow_updated';
      data: {
        project_slug?: string;
        flow_id?: string;
        id?: string;
      };
    }
  | {
      type: 'flow_deleted';
      data: {
        project_slug?: string;
        flow_id?: string;
        id?: string;
      };
    }
  | {
      type: 'flow_block_updated';
      data: {
        project_slug?: string;
        block_id?: string;
      };
    }
  | {
      type: 'flow_draft_updated';
      data: {
        project_slug?: string;
        draft_id?: string;
        revision?: number;
      };
    }
  | {
      type: 'flow_run_updated';
      data: Record<string, unknown>;
    }
  | {
      type: 'flow_step_event';
      data: Record<string, unknown>;
    }
  | {
      type: 'flow_step_event_recorded';
      data: Record<string, unknown>;
    }
  | {
      type: 'flow_step_trace_appended';
      data: {
        project_slug?: string;
        flow_id?: string;
        run_id?: string;
        step_id?: string;
        entry?: unknown;
      };
    }
  | {
      type: 'flow_step_updated';
      data: Record<string, unknown>;
    }
  | {
      type: 'flow_proposal_updated';
      data: Record<string, unknown>;
    }
  | {
      type: 'flow_fixture_updated';
      data: Record<string, unknown>;
    };

export type DiffSource = 'local_git' | 'github';

export type DiffFileStatus = 'added' | 'modified' | 'deleted' | 'renamed' | 'binary';

export type DiffLineKind = 'context' | 'add' | 'del';

export interface DiffLine {
  kind: DiffLineKind;
  old_line?: number | null;
  new_line?: number | null;
  text: string;
}

export interface DiffHunk {
  header: string;
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  lines: DiffLine[];
}

export interface DiffFile {
  path: string;
  old_path?: string | null;
  status: DiffFileStatus;
  binary: boolean;
  additions: number;
  deletions: number;
  truncated: boolean;
  hunks: DiffHunk[];
}

export interface FailedCheck {
  name: string;
  conclusion: string;
  url?: string | null;
  log_tail?: string | null;
  log_note?: string | null;
}

/** `GET /api/items/{id}/checks` */
export interface ItemChecks {
  item_id: string;
  pr_number: number;
  stale: boolean;
  head_sha: string;
  failed: FailedCheck[];
}

export interface ItemDiffResponse {
  item_id: string;
  pr_number?: number | null;
  base_ref: string;
  base_sha?: string | null;
  head_sha: string;
  source: DiffSource;
  stale: boolean;
  current_head_sha?: string | null;
  truncated: boolean;
  total_files: number;
  total_additions: number;
  total_deletions: number;
  files: DiffFile[];
}

export interface DispatchConfigProjectSummary {
  slug: string;
  enabled: boolean;
  cwd: string;
  allow_agent_worktree_edit: boolean;
  allow_approval_gated_merge: boolean;
  lead_agent?: string | null;
}

export interface DispatchConfigAgentSummary {
  agent_id: string;
  display_name?: string | null;
  runtime: string;
  enabled: boolean;
  permission_profile: string;
  model?: string | null;
  allowed_projects: string[];
  max_concurrent: number;
  daily_turn_cap: number;
  turn_timeout_secs: number;
  rotate_after_turns: number;
  rotate_after_idle_secs: number;
  max_agent_bounces: number;
  custom_allowed_tools_count: number;
  extra_args_count: number;
}

export interface DispatchConfigSummary {
  enabled: boolean;
  hub_url: string;
  poll_interval_secs: number;
  waiter_grace_secs: number;
  projects: DispatchConfigProjectSummary[];
  agents: DispatchConfigAgentSummary[];
}

export interface DispatchConfigValidation {
  valid: boolean;
  error?: string | null;
  line?: number | null;
  column?: number | null;
  warnings: string[];
  summary?: DispatchConfigSummary | null;
}

export interface DispatchConfigDocumentResponse {
  path: string;
  exists: boolean;
  content: string;
  sha256: string;
  dispatcher_active: boolean;
  starter_template: string;
  validation: DispatchConfigValidation;
}

export interface SaveDispatchConfigResponse {
  path: string;
  content: string;
  sha256: string;
  dispatcher_active: boolean;
  reloaded: boolean;
  restart_required: boolean;
  reload_note: string;
  validation: DispatchConfigValidation;
}

export type ConnectionState = 'live' | 'connecting' | 'reconnecting' | 'offline';

export type GoalKind = 'numeric' | 'checklist';
export type GoalDirection = 'lower' | 'higher';
export type GoalStatus = 'draft' | 'active' | 'met' | 'stalled' | 'paused' | 'archived';
export type GoalLinkKind = 'milestone' | 'item' | 'thread';
export type GoalEvidenceSource = 'hub_measured' | 'hypothesis' | 'checklist';
export type GoalCheckinCadence = 'manual' | 'every_6h' | 'daily' | 'on_merge';
export type GoalStopReason = 'target_met' | 'budget_exhausted' | 'flat_streak';
export type GoalAutonomyLevel = 'advise' | 'plan_and_build' | 'full_auto';
export type GoalCrewRole = 'lead' | 'builder' | 'critic' | 'researcher' | 'general';

export interface GoalCrewMember {
  agent_id: string;
  role: GoalCrewRole;
}

export interface GoalChecklistItem {
  id: string;
  text: string;
  done: boolean;
  proof?: string | null;
}

export interface GoalLink {
  goal_id: string;
  target_kind: GoalLinkKind;
  target_id: string;
  checklist_item_id?: string | null;
  created_by: string;
  created_at: string;
}

export interface GoalAutonomy {
  autonomy_level: GoalAutonomyLevel;
  agent_edits: boolean;
  auto_drive: boolean;
  auto_merge: boolean;
  auto_resume_daily: boolean;
  max_concurrent_tasks: number;
  crew: GoalCrewMember[];
}

export type UpdateGoalAutonomyInput = Partial<GoalAutonomy>;

export interface Goal {
  id: string;
  project_slug: string;
  title: string;
  statement: string;
  kind: GoalKind;
  status: GoalStatus;
  metric_name?: string | null;
  metric_unit?: string | null;
  direction?: GoalDirection | null;
  verify_suite?: string | null;
  baseline_value?: number | null;
  current_value?: number | null;
  target_value?: number | null;
  checklist: GoalChecklistItem[];
  daily_turn_budget: number;
  checkin_cadence: GoalCheckinCadence;
  stop_after_flat_checkins: number;
  paused_reason?: GoalStopReason | null;
  paused_at?: string | null;
  thread_id?: string | null;
  /** Absent on hubs older than per-goal autonomy. */
  autonomy?: GoalAutonomy;
  /** Operator steering note injected into agent prompts when set. */
  steering_focus?: string | null;
  /** Live turns consumed today (UTC) across this goal's scopes. */
  turns_used_today?: number;
  /** Live per-agent turn counts today (UTC) across this goal's scopes. */
  turns_by_agent?: Record<string, number>;
  created_by: string;
  created_at: string;
  updated_at: string;
  progress_pct?: number | null;
  uses_log_scale: boolean;
  links: GoalLink[];
}

export interface GoalEvidence {
  id: string;
  goal_id: string;
  project_slug: string;
  source: GoalEvidenceSource;
  value?: number | null;
  verification_run_id?: string | null;
  commit_sha?: string | null;
  attachment_id?: string | null;
  summary: string;
  recorded_by: string;
  created_at: string;
}

export interface CreateGoalInput {
  title: string;
  statement?: string;
  kind?: GoalKind;
  status?: GoalStatus;
  metric_name?: string;
  metric_unit?: string;
  direction?: GoalDirection;
  verify_suite?: string;
  baseline_value?: number;
  target_value?: number;
  checklist?: GoalChecklistItem[];
  daily_turn_budget?: number;
  checkin_cadence?: GoalCheckinCadence;
  stop_after_flat_checkins?: number;
  thread_id?: string;
}

export interface UpdateGoalInput {
  title?: string;
  statement?: string;
  status?: GoalStatus;
  metric_name?: string;
  clear_metric_name?: boolean;
  metric_unit?: string;
  clear_metric_unit?: boolean;
  direction?: GoalDirection;
  verify_suite?: string;
  clear_verify_suite?: boolean;
  baseline_value?: number;
  clear_baseline_value?: boolean;
  target_value?: number;
  clear_target_value?: boolean;
  checklist?: GoalChecklistItem[];
  daily_turn_budget?: number;
  checkin_cadence?: GoalCheckinCadence;
  stop_after_flat_checkins?: number;
  thread_id?: string;
  clear_thread_id?: boolean;
  steering_focus?: string | null;
  clear_steering_focus?: boolean;
}

export interface RecordGoalEvidenceInput {
  source: GoalEvidenceSource;
  value?: number;
  verification_run_id?: string;
  commit_sha?: string;
  attachment_id?: string;
  summary?: string;
}

export type GoalCheckinStatus =
  | 'awaiting_measurement'
  | 'completed'
  | 'stopped'
  | 'cancelled';

export interface GoalCheckin {
  id: string;
  goal_id: string;
  project_slug: string;
  round_number: number;
  trigger_kind: 'schedule' | 'on_merge' | 'manual';
  trigger_ref: string;
  thread_id?: string | null;
  message_seq?: number | null;
  status: GoalCheckinStatus;
  target_sha?: string | null;
  verification_run_id?: string | null;
  evidence_id?: string | null;
  baseline_value?: number | null;
  previous_value?: number | null;
  measured_value?: number | null;
  delta?: number | null;
  flat_streak: number;
  turns_used_today: number;
  daily_turn_budget: number;
  regressed: boolean;
  stop_reason?: GoalStopReason | null;
  decision_id?: string | null;
  summary: string;
  created_at: string;
  completed_at?: string | null;
}

export interface RunGoalCheckinResponse {
  checkin: GoalCheckin;
  goal: Goal;
}

export type GoalMeetingScheduleKind = 'interval' | 'on_queue_empty' | 'on_merge' | 'manual';
export type GoalMeetingPostMode = 'linked_thread_with_recap' | 'goal_thread_inline';
export type GoalMeetingStatus =
  | 'discussing'
  | 'committing'
  | 'completed'
  | 'cancelled'
  | 'failed';

export interface GoalMeetingConfig {
  id: string;
  goal_id: string;
  title: string;
  enabled: boolean;
  schedule_kind: GoalMeetingScheduleKind;
  interval_mins?: number | null;
  participants: GoalCrewMember[];
  scribe_agent_id?: string | null;
  agenda_prompt: string;
  discussion_rounds: number;
  max_turns: number;
  allow_actions: boolean;
  post_mode: GoalMeetingPostMode;
  last_run_at?: string | null;
  created_at: string;
  updated_at: string;
}

export interface UpsertGoalMeetingConfigInput {
  title?: string;
  enabled?: boolean;
  schedule_kind?: GoalMeetingScheduleKind;
  interval_mins?: number | null;
  participants?: GoalCrewMember[];
  scribe_agent_id?: string | null;
  agenda_prompt?: string;
  discussion_rounds?: number;
  max_turns?: number;
  allow_actions?: boolean;
  post_mode?: GoalMeetingPostMode;
}

export interface GoalMeetingRecap {
  summary: string;
  decisions: string[];
  tasks_created: string[];
  blockers: string[];
  experiments_proposed: string[];
  needs_human: string[];
}

export interface GoalMeeting {
  id: string;
  goal_id: string;
  config_id?: string | null;
  project_slug: string;
  title: string;
  trigger_kind: string;
  trigger_ref: string;
  status: GoalMeetingStatus;
  post_mode?: GoalMeetingPostMode;
  transcript_thread_id?: string | null;
  recap_message_seq?: number | null;
  participants: GoalCrewMember[];
  scribe_agent_id?: string | null;
  agenda_prompt?: string;
  discussion_rounds: number;
  max_turns: number;
  allow_actions?: boolean;
  current_round: number;
  speaker_index: number;
  turns_taken: number;
  active_run_id?: string | null;
  recap?: GoalMeetingRecap | null;
  started_at: string;
  completed_at?: string | null;
  error?: string | null;
}

export interface StartGoalMeetingInput {
  config_id?: string;
  title?: string;
  agenda_prompt?: string;
  participants?: GoalCrewMember[];
  scribe_agent_id?: string;
  discussion_rounds?: number;
  max_turns?: number;
  allow_actions?: boolean;
  post_mode?: GoalMeetingPostMode;
}

export interface TriggerGoalPlanResponse {
  triggered: boolean;
  message_seq?: number | null;
  meeting_id?: string | null;
}

export type GoalStepSubmissionStatus =
  | 'pending_review'
  | 'approved'
  | 'changes_requested'
  | 'deferred';

export interface GoalStepSubmission {
  id: string;
  goal_id: string;
  checklist_item_id: string;
  project_slug: string;
  submitted_by: string;
  summary: string;
  proof?: string | null;
  attachment_ids: string[];
  item_ids: string[];
  approval_id?: string | null;
  status: GoalStepSubmissionStatus;
  reviewer_notes?: string | null;
  created_at: string;
  decided_at?: string | null;
}

export interface SubmitGoalStepInput {
  checklist_item_id: string;
  summary: string;
  proof?: string;
  attachment_ids?: string[];
  item_ids?: string[];
}

export type GoalExperimentStatus =
  | 'proposed'
  | 'running'
  | 'kept'
  | 'discarded'
  | 'inconclusive';

export interface GoalExperiment {
  id: string;
  goal_id: string;
  project_slug: string;
  title: string;
  hypothesis: string;
  status: GoalExperimentStatus;
  branch?: string | null;
  item_id?: string | null;
  pr_number?: number | null;
  baseline_value?: number | null;
  result_value?: number | null;
  delta?: number | null;
  attachment_ids: string[];
  outcome_notes?: string | null;
  memory_id?: string | null;
  proposed_by: string;
  created_at: string;
  updated_at: string;
}

export interface UpsertGoalExperimentInput {
  id?: string;
  title: string;
  hypothesis?: string;
  status?: GoalExperimentStatus;
  branch?: string | null;
  item_id?: string | null;
  pr_number?: number | null;
  baseline_value?: number | null;
  result_value?: number | null;
  delta?: number | null;
  attachment_ids?: string[];
  outcome_notes?: string | null;
}

export type ParticipantKind = 'human' | 'agent';

export type ServiceHealth = 'ok' | 'down';

export interface CallHealth {
  worker: ServiceHealth;
  stt: ServiceHealth;
  tts: ServiceHealth;
}

export type CallAgentState =
  | 'active'
  | 'paused'
  | 'usage_limit'
  | 'daily_cap'
  | 'turn_budget';

export interface CallUsage {
  stt_audio_ms: number;
  tts_characters: number;
  router_input_tokens: number;
  router_output_tokens: number;
  agent_turns: number;
  stt_cost_usd: number;
  tts_cost_usd: number;
  router_cost_usd: number;
  agent_cost_usd: number;
  total_cost_usd: number;
}

export interface CallParticipant {
  handle: string;
  kind: ParticipantKind;
  joined_at: string;
  left_at: string | null;
  state?: CallAgentState | null;
  state_detail?: string | null;
  replies_used?: number | null;
  reply_budget?: number | null;
}

export interface Call {
  id: string;
  project_slug: string;
  title: string;
  started_by: string;
  started_at: string;
  ended_at: string | null;
  ended_by: string | null;
  participants: CallParticipant[];
  /** Whether the hub owner has let this call's agents post and file tasks, not only read. */
  agents_can_act?: boolean;
  /** Settings decides `agents_can_act` for every call, so the call has no switch of its own. */
  actions_fixed?: boolean;
  health?: CallHealth | null;
  usage?: CallUsage | null;
  /** Where the worker's router sends the transcript; absent without a router. */
  router?: string | null;
  summary?: CallSummary | null;
  /** Agents with something to say, in queue order (Voice 2b). */
  hands?: CallHand[] | null;
  /** The agent whose reply is with the voice worker. */
  speaking?: string | null;
}

/** `drafting`: preparing. `raised`: waiting to be called on. `called`: next to speak. */
export type CallHandState = 'drafting' | 'raised' | 'called';

export interface CallHand {
  agent_id: string;
  state: CallHandState;
  reason: 'addressed' | 'called_on' | 'router' | 'feedback';
  request_id: string;
  preview: string | null;
  /** Whether the answer is written. */
  ready: boolean;
  /** Whether the conversation has moved past the draft. */
  stale: boolean;
  requested_at: string;
  raised_at: string | null;
  called_at: string | null;
}

/** Written by an agent that was in the call, once it has ended. */
export interface CallSummary {
  text: string;
  author: string;
  created_at: string;
}

export interface VoiceStatus {
  enabled: boolean;
}

export interface CallTicket {
  url: string;
  identity: string;
  token: string;
  expires_at: string;
}

export interface JoinCallResponse extends CallTicket {
  call: Call;
}

export interface CallLine {
  seq: number | null;
  call_id: string;
  project_slug: string;
  utterance_id: string;
  speaker: string;
  kind: ParticipantKind;
  text: string;
  started_at_ms: number;
  final: boolean;
  interrupted: boolean;
  /** A screenshot a person shared with this line. */
  attachment_id?: string | null;
}

export type ProposalKind = 'task' | 'bug';

export type ProposalState = 'proposed' | 'revising' | 'approved' | 'denied';

export interface CallProposal {
  id: string;
  call_id: string;
  project_slug: string;
  kind: ProposalKind;
  title: string;
  description: string;
  proposed_by: string;
  proposed_by_kind: ParticipantKind;
  version: number;
  state: ProposalState;
  feedback: string | null;
  feedback_by: string | null;
  item_id: string | null;
  decided_by: string | null;
  /** Attachment IDs of screenshots shared in the call. */
  screenshots?: string[];
  created_at: string;
  updated_at: string;
}

export interface CreateCallProposalInput {
  kind: ProposalKind;
  title: string;
  description?: string;
  screenshots?: string[];
}

export interface EditCallProposalInput {
  version: number;
  kind?: ProposalKind;
  title?: string;
  description?: string;
  screenshots?: string[];
}
