import * as Clipboard from 'expo-clipboard';
import * as Haptics from 'expo-haptics';
import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { AppState, Platform } from 'react-native';

import {
  BUNDLED_LATEST_VERSION,
  BUNDLED_RELEASES,
} from '@/data/releases';
import { ApiError, type BridgeApiClient, createBridgeApi } from '@/lib/api';
import { createFlowsApi, type FlowsApiClient } from '@/lib/flows-api';
import { countNeedsYouFlows } from '@/lib/flows-helpers';
import type { FlowRunSummary } from '@/types/flows';
import { buildFlowsTabHref, type BridgeLinkTarget } from '@/lib/bridge-links';
import { isHiddenSendToMessage } from '@/lib/format';
import {
  clearStoredCredentials,
  getDefaultServerUrl,
  loadStoredCredentials,
  saveStoredCredentials,
} from '@/lib/auth-storage';
import {
  fetchNativePushRegistration,
  syncAppIconBadge,
  type PushPermissionState,
} from '@/lib/notifications';
import { composerDrafts } from '@/lib/composer-drafts';
import { sameNotStarted } from '@/lib/not-started';
import { readPref, writePref } from '@/lib/prefs-storage';
import { ProjectSwitchTracker } from '@/lib/project-switch';
import {
  isSubagentActiveStatus,
  mergeSubagentList,
  reconcileAuthoritativeRuns,
  sortSubagents,
} from '@/lib/run-lifecycle';
import { startWebSseStream } from '@/lib/sse';
import { reconcileAgentProfilesMap } from '@/lib/thread-window';
import type {
  AcceptanceCriterion,
  ActiveWaiter,
  AgentDispatchSettings,
  AgentPresence,
  AgentRunStats,
  AgentTelemetry,
  ApnsStatus,
  ApprovalRequest,
  AttachmentMeta,
  AutopilotRecipeCatalog,
  AutopilotRule,
  AutopilotRun,
  BootstrapResponse,
  BridgesStatusResponse,
  BuildLeaseSnapshot,
  CallerInfo,
  ConnectionState,
  CreateAutopilotRuleInput,
  CreateGithubRepoProjectInput,
  CreateGithubRepoProjectResponse,
  CreateMilestoneInput,
  DecideApprovalInput,
  DispatchControl,
  WorkQueueStatus,
  DispatchRun,
  DispatchRunState,
  ForumThread,
  GithubRepoOptionsResponse,
  HubEvent,
  ItemKind,
  ItemStatus,
  Message,
  MessageReadEvent,
  Milestone,
  NotificationPreferences,
  OnboardAutopilotsResponse,
  PendingChatJump,
  Priority,
  Project,
  ProjectChannel,
  ProjectDispatchSettings,
  ProjectDispatchSettingsPatch,
  ProjectMemberProfile,
  RedactedPushDevice,
  ReleaseNote,
  ResourceLock,
  ReviewFinding,
  ReviewRecord,
  ReviewSummary,
  ReviewVerdict,
  RunDetailResponse,
  RunEvent,
  SendMessageToResponse,
  SessionRoute,
  SetAgentAvatarInput,
  SetProjectIconInput,
  SteerMode,
  SubagentTask,
  TestPushReport,
  ThreadWakeMode,
  TriggerVerificationsResponse,
  TypingIndicator,
  UpdateAutopilotRuleInput,
  UpdateMilestoneInput,
  UpdateMyProfileInput,
  UpsertProjectInput,
  UserProfile,
  VerificationRun,
  WorkItem,
} from '@/types/bridge';

const PROJECT_PREF_KEY = 'bridge.active_project';

export type AuthPhase = 'checking' | 'unauthenticated' | 'authenticated';

export type QuickRefTarget =
  | { kind: 'pr'; prNumber: number }
  | { kind: 'sha'; sha: string }
  | null;

export interface ToastItem {
  id: number;
  message: string;
  tone: 'info' | 'success' | 'warning' | 'danger';
}

interface BridgeStoreValue {
  api: BridgeApiClient;
  flowsApi: FlowsApiClient;
  authPhase: AuthPhase;
  authError: string | null;
  serverUrl: string;
  authToken: string;
  devNoAuth: boolean;
  caller: CallerInfo | null;
  projects: Project[];
  activeProjectSlug: string;
  activeProject: Project | null;
  projectMembers: ProjectMemberProfile[];
  humanMembersById: Map<string, ProjectMemberProfile>;
  agents: AgentPresence[];
  items: WorkItem[];
  milestones: Milestone[];
  reviewsByItem: Record<string, ReviewRecord[]>;
  reviewSummaries: Record<string, ReviewSummary>;
  locks: ResourceLock[];
  messages: Message[];
  threads: ForumThread[];
  approvals: ApprovalRequest[];
  followedThreadIds: string[];
  customChannels: string[];
  notificationPrefs: NotificationPreferences | null;
  apnsStatus: ApnsStatus | null;
  pushDevices: RedactedPushDevice[];
  dispatchControl: DispatchControl;
  sessionRoutes: SessionRoute[];
  activeWaiters: ActiveWaiter[];
  agentDispatchSettings: AgentDispatchSettings[];
  projectDispatchSettings: ProjectDispatchSettings[];
  activeRuns: DispatchRun[];
  inspectedRunId: string | null;
  inspectedRunNonce: number;
  verifications: VerificationRun[];
  autopilots: AutopilotRule[];
  agentTelemetry: AgentTelemetry[];
  buildLeases: BuildLeaseSnapshot | null;
  subagents: SubagentTask[];
  memoryRevision: number;
  bumpMemoryRevision: () => void;
  goalsRevision: number;
  bumpGoalsRevision: () => void;
  flowsRevision: number;
  bumpFlowsRevision: () => void;
  flowRuns: FlowRunSummary[];
  flowsNeedsYouCount: number;
  lastFlowLiveEvent: {
    type: string;
    data: Record<string, unknown>;
    seq: number;
  } | null;
  refreshFlowRuns: (projectOverride?: string) => Promise<void>;
  latestSeq: number;
  bridges: BridgesStatusResponse;
  connectionState: ConnectionState;
  lastSyncedAt: number | null;
  loading: boolean;
  syncingGitHub: boolean;
  activeChannel: string;
  unreadByChannel: Record<string, number>;
  totalUnread: number;
  viewingChatTab: boolean;
  quickRef: QuickRefTarget;
  toasts: ToastItem[];
  loadingOlderChannel: string | null;
  hasMoreMessages: (channel: string) => boolean;
  loadOlderMessages: (channel: string) => Promise<number>;
  loadMessagesAroundSeq: (channel: string, targetSeq: number) => Promise<boolean>;
  pendingChatJump: PendingChatJump | null;
  setPendingChatJump: (jump: PendingChatJump | null) => void;
  setQuickRef: (target: QuickRefTarget) => void;
  setViewingChatTab: (viewing: boolean) => void;
  setActiveChannel: (channel: string) => void;
  signIn: (opts: { serverUrl?: string; token: string }) => Promise<void>;
  signOut: () => Promise<void>;
  selectProject: (slug: string) => Promise<void>;
  refreshAll: (projectOverride?: string) => Promise<void>;
  postMessage: (channel: string, body: string, mirrorToDiscord?: boolean) => Promise<Message>;
  pinMessage: (seq: number, pinned: boolean) => Promise<Message>;
  sendMessageTo: (seq: number, targets: string[]) => Promise<SendMessageToResponse>;
  sendThreadTo: (threadId: string, targets: string[]) => Promise<SendMessageToResponse>;
  ackMessages: (seqs: number[]) => Promise<void>;
  setTyping: (channel: string, typing: boolean, status?: string, ttlSecs?: number) => void;
  uploadAttachment: (payload: {
    filename: string;
    content_type?: string;
    data_base64: string;
  }) => Promise<AttachmentMeta>;
  updateMyProfile: (payload: UpdateMyProfileInput) => Promise<UserProfile>;
  createThread: (payload: {
    projectSlug?: string;
    title: string;
    body: string;
    category: string;
    tags: string[];
    pinned?: boolean;
    silentToast?: boolean;
  }) => Promise<ForumThread>;
  createChannel: (name: string) => Promise<ProjectChannel>;
  refreshNotificationSettings: () => Promise<void>;
  updateNotificationPrefs: (
    patch: Partial<
      Pick<
        NotificationPreferences,
        'enabled' | 'direct_mentions' | 'followed_threads' | 'prs_merged' | 'needs_you'
      >
    >,
  ) => Promise<NotificationPreferences>;
  enableDevicePushNotifications: (promptIfNeeded?: boolean) => Promise<{
    permission: PushPermissionState;
    registered: boolean;
    error?: string;
  }>;
  sendTestPush: () => Promise<TestPushReport>;
  updateThread: (
    id: string,
    patch: {
      pinned?: boolean;
      locked?: boolean;
      archived?: boolean;
      wake_mode?: ThreadWakeMode;
    },
  ) => Promise<ForumThread>;
  deleteThread: (id: string) => Promise<void>;
  setThreadFollow: (threadId: string, following: boolean) => Promise<boolean>;
  loadChannelApprovals: (channel: string, projectOverride?: string) => Promise<ApprovalRequest[]>;
  loadApprovalById: (id: string) => Promise<ApprovalRequest | null>;
  decideApproval: (
    id: string,
    decisionOrInput: string | DecideApprovalInput,
    note?: string,
  ) => Promise<ApprovalRequest>;
  cancelApproval: (id: string) => Promise<ApprovalRequest>;
  syncGitHub: (projectSlug?: string) => Promise<void>;
  upsertProject: (payload: UpsertProjectInput) => Promise<Project>;
  setProjectIcon: (slug: string, payload: SetProjectIconInput) => Promise<Project>;
  setAgentAvatar: (agentId: string, payload: SetAgentAvatarInput) => Promise<AgentPresence>;
  getGithubRepoOptions: () => Promise<GithubRepoOptionsResponse>;
  createProjectWithGithubRepo: (
    payload: CreateGithubRepoProjectInput,
  ) => Promise<CreateGithubRepoProjectResponse>;
  setDispatchPaused: (paused: boolean) => Promise<DispatchControl>;
  getWorkQueue: (projectSlug?: string) => Promise<WorkQueueStatus>;
  /** Starts a project shift that stops at `stopAt`, or ends the running one when it is null. */
  setWorkQueueShift: (stopAt: string | null, projectSlug?: string) => Promise<WorkQueueStatus>;
  /** Opts an agent in or out of a project's work queue (enforced to the agent's human counterpart). */
  setWorkQueueAgentOptIn: (
    agentId: string,
    optedIn: boolean,
    projectSlug?: string,
  ) => Promise<WorkQueueStatus>;
  resetSessionRoute: (routeId: string) => Promise<SessionRoute>;
  updateAgentDispatchSettings: (
    agentId: string,
    patch: Partial<
      Pick<
        AgentDispatchSettings,
        | 'enabled'
        | 'max_concurrent'
        | 'daily_turn_cap'
        | 'turn_timeout_secs'
        | 'max_agent_bounces'
        | 'rotate_after_turns'
        | 'allowed_projects'
      >
    >,
  ) => Promise<AgentDispatchSettings>;
  updateProjectDispatchSettings: (
    slug: string,
    patch: ProjectDispatchSettingsPatch,
  ) => Promise<ProjectDispatchSettings>;
  createItem: (payload: {
    title: string;
    kind: ItemKind;
    priority?: Priority;
    status?: ItemStatus;
    description?: string;
    parent_id?: string;
    blocked_by?: string[];
    acceptance_criteria?: { id?: string; text: string; done?: boolean; proof?: string }[];
    milestone_id?: string;
  }) => Promise<WorkItem>;
  updateItem: (
    id: string,
    patch: {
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
    },
  ) => Promise<WorkItem>;
  deleteItem: (id: string) => Promise<void>;
  createMilestone: (payload: CreateMilestoneInput) => Promise<Milestone>;
  updateMilestone: (id: string, patch: UpdateMilestoneInput) => Promise<Milestone>;
  deleteMilestone: (id: string) => Promise<{ unscheduled_items: number }>;
  copyHandoff: (params: {
    project?: string;
    channel?: string;
    thread_id?: string;
    item_id?: string;
    max_chars?: number;
  }) => Promise<boolean>;
  claimItem: (id: string, note?: string) => Promise<WorkItem>;
  releaseItem: (id: string, nextStatus?: ItemStatus) => Promise<WorkItem>;
  updateItemStatus: (id: string, status: ItemStatus) => Promise<WorkItem>;
  submitReview: (
    itemId: string,
    payload: {
      head_sha: string;
      verdict: ReviewVerdict;
      summary: string;
      findings?: ReviewFinding[];
      post_to_github?: boolean;
    },
  ) => Promise<void>;
  copyText: (text: string, label?: string) => Promise<void>;
  showToast: (message: string, tone?: ToastItem['tone']) => void;
  releases: ReleaseNote[];
  latestRelease: ReleaseNote | null;
  seenReleaseVersions: string[];
  hasUnseenRelease: boolean;
  pendingApprovals: ApprovalRequest[];
  pendingApprovalsTotal: number;
  whatsNewOpen: boolean;
  whatsNewInitialVersion: string | null;
  openWhatsNew: (version?: string) => void;
  closeWhatsNew: (markSeen?: boolean, version?: string) => Promise<void>;
  refreshAgentTelemetry: () => Promise<void>;
  refreshBuildLeases: () => Promise<BuildLeaseSnapshot | null>;
  releaseBuildLease: (
    id: string,
  ) => Promise<{ released: boolean; snapshot: BuildLeaseSnapshot }>;
  refreshSubagents: (params?: {
    project?: string;
    active_only?: boolean;
    limit?: number;
  }) => Promise<SubagentTask[]>;
  cancelSubagent: (id: string, reason?: string) => Promise<SubagentTask>;
  openRunInspector: (runId: string) => void;
  closeRunInspector: () => void;
  openedFileAttachment: OpenedFileAttachment | null;
  openFileAttachment: (target: OpenedFileAttachment) => void;
  closeFileAttachment: () => void;
  listRuns: (params?: {
    project?: string;
    scope_key?: string;
    agent_id?: string;
    state?: DispatchRunState;
    active?: boolean;
    limit?: number;
  }) => Promise<DispatchRun[]>;
  fetchRunDetail: (
    runId: string,
    params?: { after_seq?: number; limit?: number },
  ) => Promise<RunDetailResponse>;
  cancelRun: (runId: string) => Promise<DispatchRun>;
  steerRun: (runId: string, text: string, mode: SteerMode) => Promise<DispatchRun>;
  getAgentStats: (agentId: string, days?: number) => Promise<AgentRunStats>;
  loadVerifications: (params?: {
    project_slug?: string;
    sha?: string;
    suite?: string;
    limit?: number;
  }) => Promise<VerificationRun[]>;
  triggerVerifications: (payload: {
    project_slug?: string;
    sha: string;
    suites?: string[];
    force?: boolean;
  }) => Promise<TriggerVerificationsResponse>;
  loadAutopilots: (projectOverride?: string) => Promise<AutopilotRule[]>;
  loadAutopilotRecipes: (projectOverride?: string) => Promise<AutopilotRecipeCatalog | null>;
  onboardAutopilots: (options?: {
    project_slug?: string;
    recipe_keys?: string[];
    include_workflow_defaults?: boolean;
  }) => Promise<OnboardAutopilotsResponse>;
  createAutopilot: (
    payload: Omit<CreateAutopilotRuleInput, 'project_slug'> & { project_slug?: string },
  ) => Promise<AutopilotRule>;
  updateAutopilot: (id: string, patch: UpdateAutopilotRuleInput) => Promise<AutopilotRule>;
  deleteAutopilot: (id: string) => Promise<void>;
  runAutopilotNow: (id: string) => Promise<{ run: AutopilotRun; rule: AutopilotRule }>;
  listAutopilotRuns: (id: string, limit?: number) => Promise<AutopilotRun[]>;
  subscribeHubEvents: (listener: (event: HubEvent) => void) => () => void;
}

const EMPTY_BRIDGES: BridgesStatusResponse = {
  github: {
    enabled: false,
    connected: false,
    repo: null,
    last_sync_at: null,
    error: null,
    main_checks: null,
  },
  discord: { enabled: false, connected: false, channel_id: null, last_sync_at: null, error: null },
};

const EMPTY_DISPATCH_CONTROL: DispatchControl = {
  paused: false,
  updated_at: '',
  updated_by: null,
};

export type ResolvedBridgeNavigation =
  | { kind: 'route'; href: string }
  | { kind: 'channel'; channel: string; seq?: number }
  | { kind: 'quick_ref'; target: QuickRefTarget }
  | { kind: 'not_found'; message: string };

export interface OpenedFileAttachment {
  id: string;
  url: string;
  filename: string;
  projectSlug?: string;
}

interface BridgeMediaValue {
  serverUrl: string;
  authToken: string;
  caller: CallerInfo | null;
  agentProfilesById: Map<string, AgentPresence>;
  humanMembersById: Map<string, ProjectMemberProfile>;
  projectIconUrlBySlug: Map<string, string>;
  setQuickRef: (target: QuickRefTarget) => void;
  openFileAttachment: (target: OpenedFileAttachment) => void;
  copyText: (text: string, label?: string) => Promise<void>;
  setActiveChannel: (channel: string) => void;
  showToast: (message: string, tone?: ToastItem['tone']) => void;
  resolveBridgeTarget: (target: BridgeLinkTarget) => ResolvedBridgeNavigation;
  decideApproval: (
    id: string,
    decisionOrInput: string | DecideApprovalInput,
    note?: string,
  ) => Promise<ApprovalRequest>;
  cancelApproval: (id: string) => Promise<ApprovalRequest>;
  sendMessageTo: (seq: number, targets: string[]) => Promise<SendMessageToResponse>;
  sendThreadTo: (threadId: string, targets: string[]) => Promise<SendMessageToResponse>;
}

interface BridgeTypingValue {
  typingIndicators: TypingIndicator[];
  activeProjectSlug: string;
  callerAgentId: string | null;
}

interface BridgeRunEventsValue {
  runEventsByRunId: Record<string, RunEvent[]>;
}

const BridgeStoreContext = createContext<BridgeStoreValue | null>(null);
const BridgeMediaContext = createContext<BridgeMediaValue | null>(null);
const BridgeTypingContext = createContext<BridgeTypingValue | null>(null);
const BridgeRunEventsContext = createContext<BridgeRunEventsValue | null>(null);

const MEMBER_JOIN_RE =
  /^\*\*(.+?)\*\*\s+joined as\s+([a-z0-9_-]+)\s+with the handle\s+`([a-z0-9._-]+)`/i;

function parseMemberJoinAnnouncement(msg: Message): ProjectMemberProfile | null {
  if (msg.author_id.toLowerCase() !== 'bridge') return null;
  const match = MEMBER_JOIN_RE.exec(msg.body.trim());
  if (!match) return null;
  const displayName = match[1]?.trim();
  const role = match[2]?.trim().toLowerCase() || 'contributor';
  const handle = match[3]?.trim().toLowerCase();
  if (!handle) return null;
  return {
    handle,
    display_name: displayName || handle,
    role,
  };
}

function mergeProjectMembers(
  base: ProjectMemberProfile[],
  incoming: ProjectMemberProfile[],
): ProjectMemberProfile[] {
  const byHandle = new Map<string, ProjectMemberProfile>();
  for (const m of base) {
    const k = m.handle.trim().toLowerCase();
    if (k) byHandle.set(k, m);
  }
  for (const m of incoming) {
    const k = m.handle.trim().toLowerCase();
    if (!k) continue;
    const prev = byHandle.get(k);
    byHandle.set(k, {
      handle: m.handle.trim(),
      display_name: m.display_name.trim() || prev?.display_name || m.handle.trim(),
      role: m.role || prev?.role || 'contributor',
      avatar_url: m.avatar_url !== undefined ? m.avatar_url : (prev?.avatar_url ?? null),
    });
  }
  return Array.from(byHandle.values()).sort(
    (a, b) => a.display_name.localeCompare(b.display_name) || a.handle.localeCompare(b.handle),
  );
}

const OLDER_MESSAGES_PAGE_SIZE = 40;
const BOOTSTRAP_FULL_THRESHOLD = 60;
const MAX_CACHED_RUN_EVENTS = 600;
const MAX_CACHED_RUNS = 40;
const MAX_CACHED_RUN_EVENT_BUCKETS = 24;

function pruneRunEventBuckets(
  prev: Record<string, RunEvent[]>,
  updatedRunId: string,
  nextEvents: RunEvent[],
  keepIds: Set<string>,
): Record<string, RunEvent[]> {
  const next: Record<string, RunEvent[]> = { ...prev, [updatedRunId]: nextEvents };
  const keys = Object.keys(next);
  if (keys.length <= MAX_CACHED_RUN_EVENT_BUCKETS) return next;
  const evictable = keys
    .filter((id) => id !== updatedRunId && !keepIds.has(id))
    .sort((a, b) => {
      const aTs = next[a]?.[next[a]!.length - 1]?.ts ?? '';
      const bTs = next[b]?.[next[b]!.length - 1]?.ts ?? '';
      return aTs.localeCompare(bTs);
    });
  let overflow = keys.length - MAX_CACHED_RUN_EVENT_BUCKETS;
  for (const id of evictable) {
    if (overflow <= 0) break;
    delete next[id];
    overflow -= 1;
  }
  return next;
}

function isRunActiveState(state: DispatchRunState): boolean {
  return state === 'queued' || state === 'claimed' || state === 'running';
}

function mergeRunList(existing: DispatchRun[], incoming: DispatchRun[]): DispatchRun[] {
  if (incoming.length === 0) return existing;
  const byId = new Map<string, DispatchRun>();
  for (const r of existing) byId.set(r.id, r);
  for (const r of incoming) byId.set(r.id, r);
  const all = Array.from(byId.values()).sort((a, b) => b.started_at.localeCompare(a.started_at));
  const active = all.filter((r) => isRunActiveState(r.state));
  const terminal = all.filter((r) => !isRunActiveState(r.state)).slice(0, MAX_CACHED_RUNS);
  const next = [...active, ...terminal];
  return reconcileByJson(existing, next);
}

function mergeRunEvents(existing: RunEvent[], incoming: RunEvent[]): RunEvent[] {
  if (incoming.length === 0) return existing;
  const bySeq = new Map<number, RunEvent>();
  for (const ev of existing) bySeq.set(ev.seq, ev);
  for (const ev of incoming) bySeq.set(ev.seq, ev);
  const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return sorted.length > MAX_CACHED_RUN_EVENTS
    ? sorted.slice(sorted.length - MAX_CACHED_RUN_EVENTS)
    : sorted;
}

const MAX_CACHED_VERIFICATIONS = 250;
const MAX_PRESERVED_CHANNEL_APPROVALS = 120;
const TRANSIENT_APPROVAL_BACKOFF_MS = 60_000;

function mergeVerifications(
  existing: VerificationRun[],
  incoming: VerificationRun[],
): VerificationRun[] {
  if (incoming.length === 0) return existing;
  const byId = new Map<string, VerificationRun>();
  for (const r of existing) byId.set(r.id, r);
  for (const r of incoming) byId.set(r.id, r);
  const sorted = Array.from(byId.values()).sort((a, b) => {
    const cmp = b.created_at.localeCompare(a.created_at);
    return cmp !== 0 ? cmp : b.id.localeCompare(a.id);
  });
  return sorted.length > MAX_CACHED_VERIFICATIONS
    ? sorted.slice(0, MAX_CACHED_VERIFICATIONS)
    : sorted;
}

function upsertByKey<T>(list: T[], item: T, keyOf: (v: T) => string): T[] {
  const key = keyOf(item);
  const idx = list.findIndex((existing) => keyOf(existing) === key);
  if (idx === -1) return [...list, item];
  const next = list.slice();
  next[idx] = { ...next[idx], ...item };
  return next;
}

function sameReads(
  a?: Message['reads'],
  b?: Message['reads'],
): boolean {
  const la = a ?? [];
  const lb = b ?? [];
  if (la.length !== lb.length) return false;
  for (let i = 0; i < la.length; i += 1) {
    if (la[i].reader_id !== lb[i].reader_id || la[i].read_at !== lb[i].read_at) {
      return false;
    }
  }
  return true;
}

function sameStringList(a?: string[], b?: string[]): boolean {
  const la = a ?? [];
  const lb = b ?? [];
  if (la.length !== lb.length) return false;
  for (let i = 0; i < la.length; i += 1) {
    if (la[i] !== lb[i]) return false;
  }
  return true;
}

function sameMessage(a: Message, b: Message): boolean {
  return (
    a.seq === b.seq &&
    a.project_slug === b.project_slug &&
    a.channel === b.channel &&
    a.author_id === b.author_id &&
    (a.author_display ?? null) === (b.author_display ?? null) &&
    (a.author_role ?? null) === (b.author_role ?? null) &&
    a.body === b.body &&
    sameStringList(a.mentions, b.mentions) &&
    Boolean(a.pinned) === Boolean(b.pinned) &&
    sameReads(a.reads, b.reads) &&
    sameNotStarted(a.not_started, b.not_started) &&
    a.source === b.source &&
    a.created_at === b.created_at
  );
}

function arraysIdenticalByRef<T>(a: T[], b: T[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function mergeReadEvents(existing: Message[], events: MessageReadEvent[]): Message[] {
  if (events.length === 0 || existing.length === 0) return existing;
  const bySeq = new Map<number, MessageReadEvent[]>();
  for (const ev of events) {
    const list = bySeq.get(ev.seq);
    if (list) list.push(ev);
    else bySeq.set(ev.seq, [ev]);
  }
  let changed = false;
  const next = existing.map((msg) => {
    const incoming = bySeq.get(msg.seq);
    if (!incoming) return msg;
    const currentReads = msg.reads ?? [];
    const existingReaders = new Set(currentReads.map((r) => r.reader_id.toLowerCase()));
    const additions: { reader_id: string; read_at: string }[] = [];
    for (const ev of incoming) {
      const lower = ev.reader_id.toLowerCase();
      if (lower === msg.author_id.toLowerCase() || existingReaders.has(lower)) continue;
      existingReaders.add(lower);
      additions.push({ reader_id: ev.reader_id, read_at: ev.read_at });
    }
    if (additions.length === 0) return msg;
    changed = true;
    const mergedReads = [...currentReads, ...additions].sort((a, b) =>
      a.read_at.localeCompare(b.read_at),
    );
    return { ...msg, reads: mergedReads };
  });
  return changed ? next : existing;
}

function mergeMessageReads(
  a?: Message['reads'],
  b?: Message['reads'],
): Message['reads'] {
  const la = a ?? [];
  const lb = b ?? [];
  if (la.length === 0) return b;
  if (lb.length === 0) return a;
  const byReader = new Map<string, { reader_id: string; read_at: string }>();
  for (const r of la) {
    byReader.set(r.reader_id.toLowerCase(), r);
  }
  let changed = false;
  for (const r of lb) {
    const key = r.reader_id.toLowerCase();
    const existing = byReader.get(key);
    if (!existing || r.read_at < existing.read_at) {
      byReader.set(key, r);
      changed = true;
    }
  }
  if (!changed) return a;
  return Array.from(byReader.values()).sort((x, y) => x.read_at.localeCompare(y.read_at));
}

function mergeSingleMessage(prev: Message | undefined, incoming: Message): Message {
  if (!prev) return incoming;
  const mergedReads = mergeMessageReads(prev.reads, incoming.reads);
  const candidate = sameReads(incoming.reads, mergedReads)
    ? incoming
    : { ...incoming, reads: mergedReads };
  return sameMessage(prev, candidate) ? prev : candidate;
}

function isHiddenInternalMessage(msg: Message): boolean {
  return isHiddenSendToMessage(msg) || msg.channel.startsWith('subagent:');
}

function mergeMessages(existing: Message[], incoming: Message[]): Message[] {
  const visibleIncoming = incoming.filter((m) => !isHiddenInternalMessage(m));
  if (visibleIncoming.length === 0) return existing;
  const bySeq = new Map<number, Message>();
  for (const m of existing) {
    if (!isHiddenInternalMessage(m)) bySeq.set(m.seq, m);
  }
  for (const m of visibleIncoming) {
    bySeq.set(m.seq, mergeSingleMessage(bySeq.get(m.seq), m));
  }
  const merged = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return arraysIdenticalByRef(existing, merged) ? existing : merged;
}

function reconcileBootstrapMessages(
  existing: Message[],
  incoming: Message[],
  preserveOlderForProject: string | null,
): Message[] {
  const existingBySeq = new Map<number, Message>();
  for (const m of existing) {
    if (!isHiddenInternalMessage(m)) existingBySeq.set(m.seq, m);
  }

  const bySeq = new Map<number, Message>();
  const minIncomingByChannel = new Map<string, number>();
  for (const m of incoming) {
    if (isHiddenInternalMessage(m)) continue;
    const prevMin = minIncomingByChannel.get(m.channel);
    if (prevMin === undefined || m.seq < prevMin) {
      minIncomingByChannel.set(m.channel, m.seq);
    }
    bySeq.set(m.seq, mergeSingleMessage(existingBySeq.get(m.seq), m));
  }

  if (preserveOlderForProject !== null) {
    for (const m of existing) {
      const chMin = minIncomingByChannel.get(m.channel);
      if (
        m.project_slug === preserveOlderForProject &&
        (chMin === undefined || m.seq < chMin) &&
        !bySeq.has(m.seq)
      ) {
        bySeq.set(m.seq, m);
      }
    }
  }

  const next = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return arraysIdenticalByRef(existing, next) ? existing : next;
}

function sameAgent(a: AgentPresence, b: AgentPresence): boolean {
  return (
    a.agent_id === b.agent_id &&
    a.display_name === b.display_name &&
    a.model === b.model &&
    a.environment === b.environment &&
    (a.avatar_url ?? null) === (b.avatar_url ?? null) &&
    a.online === b.online &&
    a.capabilities.length === b.capabilities.length
  );
}

function reconcileListByKey<T>(
  prev: T[],
  incoming: T[],
  keyOf: (v: T) => string,
  equals: (a: T, b: T) => boolean,
): T[] {
  const prevMap = new Map<string, T>();
  for (const item of prev) prevMap.set(keyOf(item), item);
  const next = incoming.map((item) => {
    const existing = prevMap.get(keyOf(item));
    return existing && equals(existing, item) ? existing : item;
  });
  return arraysIdenticalByRef(prev, next) ? prev : next;
}

function reconcileByJson<T>(prev: T, incoming: T): T {
  try {
    return JSON.stringify(prev) === JSON.stringify(incoming) ? prev : incoming;
  } catch {
    return incoming;
  }
}

function sameTypingIndicator(a: TypingIndicator, b: TypingIndicator): boolean {
  return (
    a.project_slug === b.project_slug &&
    a.channel === b.channel &&
    a.agent_id === b.agent_id &&
    (a.status ?? null) === (b.status ?? null) &&
    a.expires_at === b.expires_at
  );
}

function pruneAndReconcileTyping(
  prev: TypingIndicator[],
  incoming: TypingIndicator[],
  nowMs = Date.now(),
): TypingIndicator[] {
  const valid = incoming.filter((ind) => {
    const exp = Date.parse(ind.expires_at);
    return Number.isFinite(exp) && exp > nowMs;
  });
  if (prev.length === 0 && valid.length === 0) return prev;
  const prevMap = new Map<string, TypingIndicator>();
  for (const ind of prev) {
    prevMap.set(`${ind.project_slug}\0${ind.channel}\0${ind.agent_id.toLowerCase()}`, ind);
  }
  const next = valid.map((ind) => {
    const existing = prevMap.get(
      `${ind.project_slug}\0${ind.channel}\0${ind.agent_id.toLowerCase()}`,
    );
    return existing && sameTypingIndicator(existing, ind) ? existing : ind;
  });
  return arraysIdenticalByRef(prev, next) ? prev : next;
}

function groupReviewsByItem(reviews: ReviewRecord[]): Record<string, ReviewRecord[]> {
  const grouped: Record<string, ReviewRecord[]> = {};
  for (const r of reviews) {
    if (!grouped[r.item_id]) grouped[r.item_id] = [];
    grouped[r.item_id].push(r);
  }
  return grouped;
}

function sortMilestones(list: Milestone[]): Milestone[] {
  return [...list].sort((a, b) => {
    if (a.sort_order !== b.sort_order) return a.sort_order - b.sort_order;
    const createdCmp = a.created_at.localeCompare(b.created_at);
    if (createdCmp !== 0) return createdCmp;
    return a.id.localeCompare(b.id);
  });
}

export function BridgeStoreProvider({ children }: { children: React.ReactNode }) {
  const [authPhase, setAuthPhase] = useState<AuthPhase>('checking');
  const [authError, setAuthError] = useState<string | null>(null);
  const [serverUrl, setServerUrl] = useState<string>(() => getDefaultServerUrl());
  const [token, setToken] = useState<string>('');
  const [devNoAuth, setDevNoAuth] = useState(false);
  const [caller, setCaller] = useState<CallerInfo | null>(null);

  const [projects, setProjects] = useState<Project[]>([]);
  const [activeProjectSlug, setActiveProjectSlug] = useState<string>('');
  const [projectMembers, setProjectMembers] = useState<ProjectMemberProfile[]>([]);
  const [agents, setAgents] = useState<AgentPresence[]>([]);
  const [items, setItems] = useState<WorkItem[]>([]);
  const [milestones, setMilestones] = useState<Milestone[]>([]);
  const [reviewsByItem, setReviewsByItem] = useState<Record<string, ReviewRecord[]>>({});
  const [reviewSummaries, setReviewSummaries] = useState<Record<string, ReviewSummary>>({});
  const [locks, setLocks] = useState<ResourceLock[]>([]);
  const [messages, setMessages] = useState<Message[]>([]);
  const [threads, setThreads] = useState<ForumThread[]>([]);
  const [approvals, setApprovals] = useState<ApprovalRequest[]>([]);
  const [pendingApprovals, setPendingApprovals] = useState<ApprovalRequest[]>([]);
  const [pendingApprovalsTotal, setPendingApprovalsTotal] = useState<number>(0);
  const [followedThreadIds, setFollowedThreadIds] = useState<string[]>([]);
  const [customChannels, setCustomChannels] = useState<string[]>([]);
  const [notificationPrefs, setNotificationPrefs] = useState<NotificationPreferences | null>(null);
  const [apnsStatus, setApnsStatus] = useState<ApnsStatus | null>(null);
  const [pushDevices, setPushDevices] = useState<RedactedPushDevice[]>([]);
  const [typingIndicators, setTypingIndicators] = useState<TypingIndicator[]>([]);
  const [dispatchControl, setDispatchControl] = useState<DispatchControl>(EMPTY_DISPATCH_CONTROL);
  const [sessionRoutes, setSessionRoutes] = useState<SessionRoute[]>([]);
  const [activeWaiters, setActiveWaiters] = useState<ActiveWaiter[]>([]);
  const [agentDispatchSettings, setAgentDispatchSettings] = useState<AgentDispatchSettings[]>([]);
  const [projectDispatchSettings, setProjectDispatchSettings] = useState<ProjectDispatchSettings[]>(
    [],
  );
  const [activeRuns, setActiveRuns] = useState<DispatchRun[]>([]);
  const [runEventsByRunId, setRunEventsByRunId] = useState<Record<string, RunEvent[]>>({});
  const [inspectedRunId, setInspectedRunId] = useState<string | null>(null);
  const [inspectedRunNonce, setInspectedRunNonce] = useState<number>(0);
  const hubEventListenersRef = useRef<Set<(event: HubEvent) => void>>(new Set());
  const subscribeHubEvents = useCallback((listener: (event: HubEvent) => void) => {
    hubEventListenersRef.current.add(listener);
    return () => {
      hubEventListenersRef.current.delete(listener);
    };
  }, []);
  const [verifications, setVerifications] = useState<VerificationRun[]>([]);
  const [autopilots, setAutopilots] = useState<AutopilotRule[]>([]);
  const activeRunsRef = useRef<DispatchRun[]>(activeRuns);
  activeRunsRef.current = activeRuns;
  const inspectedRunIdRef = useRef<string | null>(inspectedRunId);
  inspectedRunIdRef.current = inspectedRunId;
  const [agentTelemetry, setAgentTelemetry] = useState<AgentTelemetry[]>([]);
  const [buildLeases, setBuildLeases] = useState<BuildLeaseSnapshot | null>(null);
  const buildLeasesRef = useRef<BuildLeaseSnapshot | null>(buildLeases);
  buildLeasesRef.current = buildLeases;
  const [subagents, setSubagents] = useState<SubagentTask[]>([]);
  const subagentsRef = useRef<SubagentTask[]>(subagents);
  subagentsRef.current = subagents;
  const [memoryRevision, setMemoryRevision] = useState<number>(0);
  const bumpMemoryRevision = useCallback(() => {
    setMemoryRevision((prev) => prev + 1);
  }, []);
  const [goalsRevision, setGoalsRevision] = useState<number>(0);
  const bumpGoalsRevision = useCallback(() => {
    setGoalsRevision((prev) => prev + 1);
  }, []);
  const [flowsRevision, setFlowsRevision] = useState<number>(0);
  const bumpFlowsRevision = useCallback(() => {
    setFlowsRevision((prev) => prev + 1);
  }, []);
  const [flowRuns, setFlowRuns] = useState<FlowRunSummary[]>([]);
  const [lastFlowLiveEvent, setLastFlowLiveEvent] = useState<{
    type: string;
    data: Record<string, unknown>;
    seq: number;
  } | null>(null);
  const [latestSeq, setLatestSeq] = useState<number>(0);
  const [bridges, setBridges] = useState<BridgesStatusResponse>(EMPTY_BRIDGES);

  const [connectionState, setConnectionState] = useState<ConnectionState>('connecting');
  const [lastSyncedAt, setLastSyncedAt] = useState<number | null>(null);
  const [loading, setLoading] = useState(false);
  const [syncingGitHub, setSyncingGitHub] = useState(false);

  const [activeChannel, setActiveChannelState] = useState<string>('general');
  const [unreadByChannel, setUnreadByChannel] = useState<Record<string, number>>({});
  const [viewingChatTab, setViewingChatTabState] = useState(false);
  const [pendingChatJump, setPendingChatJump] = useState<PendingChatJump | null>(null);
  const [quickRef, setQuickRef] = useState<QuickRefTarget>(null);
  const [openedFileAttachment, setOpenedFileAttachment] = useState<OpenedFileAttachment | null>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const [hasMoreByChannel, setHasMoreByChannel] = useState<Record<string, boolean>>({});
  const [loadingOlderChannel, setLoadingOlderChannel] = useState<string | null>(null);
  const [projectHistoryExhausted, setProjectHistoryExhausted] = useState<Record<string, boolean>>({});

  // What's New release slideshow state (server-backed per-person seen markers + local fallback)
  const [releases, setReleases] = useState<ReleaseNote[]>(BUNDLED_RELEASES);
  const [latestReleaseVersion, setLatestReleaseVersion] = useState<string>(BUNDLED_LATEST_VERSION);
  const [seenReleaseVersions, setSeenReleaseVersions] = useState<string[]>([]);
  const [releasesLoaded, setReleasesLoaded] = useState(false);
  const [releasesFromServer, setReleasesFromServer] = useState(false);
  const [whatsNewOpen, setWhatsNewOpen] = useState(false);
  const [whatsNewAutoOpened, setWhatsNewAutoOpened] = useState(false);
  const [whatsNewInitialVersion, setWhatsNewInitialVersion] = useState<string | null>(null);
  const autoOpenedReleaseRef = useRef<string | null>(null);
  const pendingApprovalIdsRef = useRef<Set<string>>(new Set());
  const currentPushTokenRef = useRef<string | null>(null);

  // Refs for synchronous access in SSE/API closures
  const serverUrlRef = useRef(serverUrl);
  const tokenRef = useRef(token);
  const latestSeqRef = useRef(latestSeq);
  const latestReadAtRef = useRef<string>('');
  const activeProjectRef = useRef(activeProjectSlug);
  const activeChannelRef = useRef(activeChannel);
  const viewingChatRef = useRef(viewingChatTab);
  const connectionStateRef = useRef<ConnectionState>(connectionState);
  const lastRenderedSyncRef = useRef<number | null>(null);
  const messagesRef = useRef<Message[]>(messages);
  const itemsRef = useRef<WorkItem[]>(items);
  const threadsRef = useRef<ForumThread[]>(threads);
  const loadingOlderRef = useRef<Set<string>>(new Set());
  const ackedSeqsRef = useRef<Set<number>>(new Set());
  const callerRef = useRef<CallerInfo | null>(caller);
  callerRef.current = caller;
  const toastIdRef = useRef(1);
  const summaryRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const authAttemptSeqRef = useRef(0);
  const switchTrackerRef = useRef<ProjectSwitchTracker | null>(null);
  if (!switchTrackerRef.current) {
    switchTrackerRef.current = new ProjectSwitchTracker();
  }

  serverUrlRef.current = serverUrl;
  tokenRef.current = token;
  latestSeqRef.current = latestSeq;
  activeProjectRef.current = activeProjectSlug;
  activeChannelRef.current = activeChannel;
  viewingChatRef.current = viewingChatTab;
  connectionStateRef.current = connectionState;
  messagesRef.current = messages;
  itemsRef.current = items;
  threadsRef.current = threads;

  const markSynced = useCallback((force = false) => {
    const now = Date.now();
    // Avoid broadcasting a context-wide re-render every 2.5s while live & idle;
    // `lastSyncedAt` is only rendered at minute granularity when degraded/reconnecting.
    if (
      force ||
      lastRenderedSyncRef.current === null ||
      connectionStateRef.current !== 'live' ||
      now - lastRenderedSyncRef.current >= 60_000
    ) {
      lastRenderedSyncRef.current = now;
      setLastSyncedAt(now);
    }
  }, []);

  const showToast = useCallback((message: string, tone: ToastItem['tone'] = 'info') => {
    const id = toastIdRef.current++;
    setToasts((prev) => [...prev.slice(-2), { id, message, tone }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 3200);
  }, []);

  const handleUnauthorized = useCallback(() => {
    authAttemptSeqRef.current += 1;
    switchTrackerRef.current!.resetSession();
    if (summaryRefreshTimerRef.current) {
      clearTimeout(summaryRefreshTimerRef.current);
      summaryRefreshTimerRef.current = null;
    }
    setLoading(false);
    setAuthPhase('unauthenticated');
    setConnectionState('offline');
  }, []);

  const api = useMemo(
    () =>
      createBridgeApi({
        getServerUrl: () => serverUrlRef.current,
        getToken: () => tokenRef.current,
        onUnauthorized: handleUnauthorized,
      }),
    [handleUnauthorized],
  );

  const flowsApi = useMemo(
    () =>
      createFlowsApi({
        getServerUrl: () => serverUrlRef.current,
        getToken: () => tokenRef.current,
        onUnauthorized: handleUnauthorized,
      }),
    [handleUnauthorized],
  );

  const refreshFlowRuns = useCallback(
    async (projectOverride?: string): Promise<void> => {
      const slug = (projectOverride ?? activeProjectRef.current)?.trim();
      if (!slug) return;
      const req = switchTrackerRef.current!.beginScopedRequest(slug);
      try {
        const fetched = await flowsApi.listFlowRuns({ project: slug, limit: 30 });
        if (!switchTrackerRef.current!.isScopedRequestCurrent(req)) return;
        setFlowRuns((prev) => reconcileByJson(prev, fetched));
      } catch {
        // Older hub without /api/flows degrades cleanly.
      }
    },
    [flowsApi],
  );

  useEffect(() => {
    if (authPhase !== 'authenticated' || !activeProjectSlug) return;
    void refreshFlowRuns(activeProjectSlug);
  }, [authPhase, activeProjectSlug, flowsRevision, refreshFlowRuns]);

  const flowsNeedsYouCount = useMemo(
    () => countNeedsYouFlows(flowRuns, activeProjectSlug || null),
    [flowRuns, activeProjectSlug],
  );

  const applyBootstrap = useCallback(
    (data: BootstrapResponse, opts?: { preserveOlder?: boolean }) => {
      const incomingProjects = data.projects ?? [];
      setProjects((prev) => reconcileByJson(prev, incomingProjects));
      const resolvedProject = data.active_project ?? incomingProjects[0]?.slug ?? '';
      const sameProject =
        Boolean(opts?.preserveOlder) &&
        Boolean(activeProjectRef.current) &&
        resolvedProject === activeProjectRef.current;

      setActiveProjectSlug((prev) => (prev === resolvedProject ? prev : resolvedProject));
      activeProjectRef.current = resolvedProject;

      setAgents((prev) =>
        reconcileListByKey(prev, data.agents ?? [], (a) => a.agent_id, sameAgent),
      );
      const announcedMembers: ProjectMemberProfile[] = [];
      for (const m of data.messages ?? []) {
        const parsed = parseMemberJoinAnnouncement(m);
        if (parsed) announcedMembers.push(parsed);
      }
      const nextMembers = mergeProjectMembers(data.project_members ?? [], announcedMembers);
      setProjectMembers((prev) => reconcileByJson(prev, nextMembers));
      setItems((prev) => reconcileByJson(prev, data.items ?? []));
      if (data.milestones) {
        setMilestones((prev) => reconcileByJson(prev, sortMilestones(data.milestones ?? [])));
      } else if (!sameProject) {
        setMilestones([]);
      }
      if (!sameProject) {
        setVerifications([]);
        setAutopilots([]);
      }
      setReviewsByItem((prev) => reconcileByJson(prev, groupReviewsByItem(data.reviews ?? [])));
      setReviewSummaries((prev) => reconcileByJson(prev, data.review_summaries ?? {}));
      setLocks((prev) => reconcileByJson(prev, data.locks ?? []));

      const incomingMessages = data.messages ?? [];
      if (!sameProject) {
        latestReadAtRef.current = '';
      }
      let newestServerRead = latestReadAtRef.current;
      let newestMsgCreated = '';
      for (const m of incomingMessages) {
        if (m.created_at > newestMsgCreated) {
          newestMsgCreated = m.created_at;
        }
        for (const r of m.reads ?? []) {
          if (r.read_at > newestServerRead) {
            newestServerRead = r.read_at;
          }
        }
      }
      if (newestServerRead) {
        latestReadAtRef.current = newestServerRead;
      } else if (newestMsgCreated && !latestReadAtRef.current) {
        latestReadAtRef.current = newestMsgCreated;
      }
      setMessages((prev) =>
        reconcileBootstrapMessages(prev, incomingMessages, resolvedProject || null),
      );

      if (resolvedProject) {
        const exhausted = incomingMessages.length < BOOTSTRAP_FULL_THRESHOLD;
        setProjectHistoryExhausted((prev) =>
          Boolean(prev[resolvedProject]) === exhausted
            ? prev
            : { ...prev, [resolvedProject]: exhausted },
        );
      }

      setThreads((prev) => reconcileByJson(prev, data.threads ?? []));
      if (data.approvals) {
        const incomingApprovals = data.approvals;
        setApprovals((prev) => {
          if (!sameProject || !resolvedProject) {
            return reconcileByJson(prev, incomingApprovals);
          }
          const incomingIds = new Set(incomingApprovals.map((a) => a.id));
          const preserved = prev
            .filter(
              (a) =>
                !incomingIds.has(a.id) &&
                a.project_slug === resolvedProject &&
                a.state !== 'pending',
            )
            .sort((a, b) => b.updated_at.localeCompare(a.updated_at))
            .slice(0, MAX_PRESERVED_CHANNEL_APPROVALS);
          const merged = [...incomingApprovals, ...preserved];
          return reconcileByJson(prev, merged);
        });
      }
      const rawIncomingPending =
        data.pending_approvals ??
        (data.approvals ? data.approvals.filter((a) => a.state === 'pending') : null);
      const incomingPending = rawIncomingPending
        ? rawIncomingPending.filter(
            (a) => a.state === 'pending' && (!resolvedProject || a.project_slug === resolvedProject),
          )
        : null;
      if (incomingPending) {
        setPendingApprovals((prev) => reconcileByJson(prev, incomingPending));
        pendingApprovalIdsRef.current = new Set(incomingPending.map((a) => a.id));
        setPendingApprovalsTotal(incomingPending.length);
      } else if (typeof data.pending_approvals_total === 'number') {
        setPendingApprovalsTotal(data.pending_approvals_total);
      }
      if (data.followed_thread_ids) {
        setFollowedThreadIds((prev) => reconcileByJson(prev, data.followed_thread_ids ?? []));
      }
      if (data.channels) {
        setCustomChannels((prev) => reconcileByJson(prev, data.channels ?? []));
      }
      if (data.notification_prefs) {
        setNotificationPrefs((prev) => reconcileByJson(prev, data.notification_prefs ?? null));
      }
      setTypingIndicators((prev) => pruneAndReconcileTyping(prev, data.typing ?? []));
      if (data.dispatch) {
        setDispatchControl((prev) => reconcileByJson(prev, data.dispatch!.control));
        setSessionRoutes((prev) => reconcileByJson(prev, data.dispatch!.routes ?? []));
        setActiveWaiters((prev) => reconcileByJson(prev, data.dispatch!.waiters ?? []));
        if (data.dispatch.agent_settings) {
          setAgentDispatchSettings((prev) =>
            reconcileByJson(prev, data.dispatch!.agent_settings ?? []),
          );
        }
        if (data.dispatch.project_settings) {
          setProjectDispatchSettings((prev) =>
            reconcileByJson(prev, data.dispatch!.project_settings ?? []),
          );
        }
        if (data.dispatch.active_runs || data.dispatch.recent_runs) {
          const authActive = data.dispatch.active_runs ?? [];
          const authRecent = data.dispatch.recent_runs ?? [];
          setActiveRuns((prev) =>
            reconcileByJson(
              prev,
              reconcileAuthoritativeRuns(
                prev,
                authActive,
                authRecent,
                resolvedProject || null,
                MAX_CACHED_RUNS,
              ),
            ),
          );
        }
      }
      if (data.agent_telemetry) {
        setAgentTelemetry((prev) => reconcileByJson(prev, data.agent_telemetry ?? []));
      }
      if (data.build_leases !== undefined) {
        setBuildLeases((prev) => reconcileByJson(prev, data.build_leases ?? null));
      }
      if (data.subagents !== undefined) {
        const nextSubagents = sortSubagents(data.subagents ?? []);
        setSubagents((prev) => reconcileByJson(prev, nextSubagents));
      } else if (!sameProject) {
        setSubagents([]);
      }
      const seq = Number(data.latest_seq ?? 0);
      setLatestSeq((prev) => (prev === seq ? prev : seq));
      latestSeqRef.current = seq;
      setBridges((prev) => reconcileByJson(prev, data.bridges ?? EMPTY_BRIDGES));
      setDevNoAuth((prev) => {
        const next = Boolean(data.auth?.dev_no_auth);
        return prev === next ? prev : next;
      });
      setCaller((prev) => reconcileByJson(prev, data.caller ?? null));
      markSynced(!opts?.preserveOlder);
    },
    [markSynced],
  );

  /**
   * Re-fetches authoritative server-computed `review_summaries` via `/api/bootstrap` and
   * replaces the entire `reviewSummaries` map so newly `approved` or `blocked` PRs (which
   * drop out of `/api/review-queue`) never stay frozen at stale summaries on Web SSE.
   */
  const refreshReviewSummaries = useCallback(
    (projectSlug: string) => {
      if (summaryRefreshTimerRef.current) {
        clearTimeout(summaryRefreshTimerRef.current);
      }
      const req = switchTrackerRef.current!.beginScopedRequest(projectSlug || null);
      summaryRefreshTimerRef.current = setTimeout(() => {
        summaryRefreshTimerRef.current = null;
        if (!switchTrackerRef.current!.isScopedRequestCurrent(req)) {
          return;
        }
        void api
          .getBootstrap(projectSlug || undefined)
          .then((boot) => {
            if (!switchTrackerRef.current!.isScopedRequestCurrent(req)) {
              return;
            }
            if (activeProjectRef.current && boot.active_project !== activeProjectRef.current) {
              return;
            }
            setReviewSummaries(boot.review_summaries ?? {});
            setItems(boot.items ?? []);
            if (boot.milestones) {
              setMilestones(sortMilestones(boot.milestones));
            }
            setReviewsByItem(groupReviewsByItem(boot.reviews ?? []));
            if (boot.bridges) {
              setBridges((prev) => reconcileByJson(prev, boot.bridges));
            }
            setLastSyncedAt(Date.now());
          })
          .catch(() => {
            // Non-fatal; next event or manual refresh will reconcile
          });
      }, 150);
    },
    [api],
  );

  useEffect(() => {
    return () => {
      if (summaryRefreshTimerRef.current) {
        clearTimeout(summaryRefreshTimerRef.current);
      }
    };
  }, []);

  const refreshAll = useCallback(
    async (projectOverride?: string) => {
      const targetProject = projectOverride ?? activeProjectRef.current;
      const req = switchTrackerRef.current!.beginBootstrap(targetProject || null, {
        tracksLoading: true,
      });
      setLoading(true);
      try {
        const boot = await api.getBootstrap(targetProject || undefined);
        const resolved = boot.active_project ?? boot.projects?.[0]?.slug ?? null;
        if (!switchTrackerRef.current!.commitBootstrap(req, resolved)) {
          return;
        }
        applyBootstrap(boot);
        if (Platform.OS !== 'web') {
          setConnectionState('live');
        }
      } finally {
        if (switchTrackerRef.current!.isLatestLoadingBootstrap(req)) {
          setLoading(false);
        }
      }
    },
    [api, applyBootstrap],
  );

  // Initial boot: restore saved serverUrl/token/project and probe /api/bootstrap
  useEffect(() => {
    let mounted = true;
    const boot = async () => {
      const [creds, savedProject] = await Promise.all([
        loadStoredCredentials(),
        readPref(PROJECT_PREF_KEY),
      ]);
      if (!mounted) return;

      const resolvedUrl = creds.serverUrl || getDefaultServerUrl();
      setServerUrl(resolvedUrl);
      serverUrlRef.current = resolvedUrl;
      setToken(creds.token);
      tokenRef.current = creds.token;

      if (Platform.OS !== 'web' && !resolvedUrl) {
        setAuthPhase('unauthenticated');
        setConnectionState('offline');
        return;
      }

      try {
        const req = switchTrackerRef.current!.beginBootstrap(savedProject || null);
        const data = await api.getBootstrap(savedProject || undefined, {
          skipAuthCallback: true,
          serverUrlOverride: resolvedUrl,
          tokenOverride: creds.token || undefined,
        });
        if (!mounted) return;
        const resolved = data.active_project ?? data.projects?.[0]?.slug ?? null;
        if (!switchTrackerRef.current!.commitBootstrap(req, resolved)) return;

        applyBootstrap(data);
        setAuthPhase('authenticated');
        setAuthError(null);
      } catch (err) {
        if (!mounted) return;
        if (err instanceof ApiError && err.status === 401) {
          setAuthPhase('unauthenticated');
          setAuthError(null);
        } else {
          setAuthPhase('unauthenticated');
          setAuthError(err instanceof Error ? err.message : 'Unable to reach Bridge server');
        }
        setConnectionState('offline');
      }
    };
    void boot();
    return () => {
      mounted = false;
    };
  }, [api, applyBootstrap]);

  // Apply one live HubEvent
  const applyHubEvent = useCallback(
    (event: HubEvent) => {
      if (hubEventListenersRef.current.size > 0) {
        for (const listener of hubEventListenersRef.current) {
          listener(event);
        }
      }
      if (
        event.type === 'caption' ||
        event.type === 'call_updated' ||
        event.type === 'proposal_updated'
      ) {
        return;
      }
      markSynced(false);
      switch (event.type) {
        case 'message_posted': {
          const msg = event.data;
          if (!msg) return;
          if (msg.seq > latestSeqRef.current) {
            latestSeqRef.current = msg.seq;
            setLatestSeq(msg.seq);
          }
          // Synthetic "Send To..." wakeups and internal subagent channels stay out of human chat.
          if (isHiddenInternalMessage(msg)) {
            return;
          }
          const sameProject =
            !activeProjectRef.current || msg.project_slug === activeProjectRef.current;
          if (!sameProject) {
            return;
          }
          setMessages((prev) => mergeMessages(prev, [msg]));
          setTypingIndicators((prev) => {
            if (prev.length === 0) return prev;
            const authorLower = msg.author_id.toLowerCase();
            const next = prev.filter(
              (ind) =>
                !(
                  ind.project_slug === msg.project_slug &&
                  ind.channel === msg.channel &&
                  ind.agent_id.toLowerCase() === authorLower
                ),
            );
            return next.length === prev.length ? prev : next;
          });

          if (sameProject) {
            const joinedMember = parseMemberJoinAnnouncement(msg);
            if (joinedMember) {
              setProjectMembers((prev) => mergeProjectMembers(prev, [joinedMember]));
            }
            if (
              !msg.channel.startsWith('item:') &&
              !msg.channel.startsWith('thread:') &&
              !msg.channel.startsWith('subagent:')
            ) {
              const isViewing =
                viewingChatRef.current && activeChannelRef.current === msg.channel;
              if (!isViewing) {
                setUnreadByChannel((prev) => ({
                  ...prev,
                  [msg.channel]: (prev[msg.channel] ?? 0) + 1,
                }));
              }
            }
            if (
              msg.channel.startsWith('thread:') &&
              !msg.external_ref?.startsWith('thread_op:')
            ) {
              const threadId = msg.channel.slice('thread:'.length);
              setThreads((prev) =>
                prev.map((t) =>
                  t.id === threadId
                    ? {
                        ...t,
                        reply_count: Number(t.reply_count ?? 0) + 1,
                        last_activity_at: msg.created_at || t.last_activity_at,
                      }
                    : t,
                ),
              );
            }
            if (
              msg.external_ref?.startsWith('main-ci-red:') ||
              msg.external_ref?.startsWith('main-ci-green:')
            ) {
              void refreshReviewSummaries(activeProjectRef.current);
            }
          }
          break;
        }
        case 'message_updated': {
          const msg = event.data;
          if (!msg || isHiddenInternalMessage(msg)) return;
          if (activeProjectRef.current && msg.project_slug !== activeProjectRef.current) return;
          setMessages((prev) => mergeMessages(prev, [msg]));
          break;
        }
        case 'item_updated': {
          const item = event.data;
          if (!item?.id) return;
          if (!activeProjectRef.current || item.project_slug === activeProjectRef.current) {
            setItems((prev) => upsertByKey(prev, item, (x) => x.id));
            refreshReviewSummaries(activeProjectRef.current);
          }
          break;
        }
        case 'item_deleted': {
          const { project_slug, item_id } = event.data;
          if (!item_id) return;
          if (!activeProjectRef.current || project_slug === activeProjectRef.current) {
            const targetChannel = `item:${item_id}`;
            setItems((prev) =>
              prev
                .filter((x) => x.id !== item_id)
                .map((x) => (x.parent_id === item_id ? { ...x, parent_id: null } : x)),
            );
            setMessages((prev) => {
              const next = prev.filter((m) => m.channel !== targetChannel);
              return next.length === prev.length ? prev : next;
            });
            refreshReviewSummaries(activeProjectRef.current);
          }
          break;
        }
        case 'review_submitted': {
          const review = event.data;
          if (!review?.id || !review.item_id) return;
          setReviewsByItem((prev) => ({
            ...prev,
            [review.item_id]: upsertByKey(prev[review.item_id] ?? [], review, (x) => x.id),
          }));
          refreshReviewSummaries(activeProjectRef.current);
          break;
        }
        case 'lock_changed': {
          const { project_slug, resource, lock } = event.data;
          if (activeProjectRef.current && project_slug !== activeProjectRef.current) return;
          setLocks((prev) => {
            const filtered = prev.filter(
              (l) => !(l.project_slug === project_slug && l.resource === resource),
            );
            return lock ? [...filtered, lock] : filtered;
          });
          break;
        }
        case 'agent_updated': {
          const agent = event.data;
          if (!agent?.agent_id) return;
          setAgents((prev) => {
            const existing = prev.find((x) => x.agent_id === agent.agent_id);
            if (existing && sameAgent(existing, agent)) return prev;
            return upsertByKey(prev, agent, (x) => x.agent_id);
          });
          setAgentTelemetry((prev) => {
            let changed = false;
            const next = prev.map((entry) => {
              if (entry.agent_id.toLowerCase() !== agent.agent_id.toLowerCase()) return entry;
              if (
                (entry.avatar_url ?? null) === (agent.avatar_url ?? null) &&
                entry.display_name === agent.display_name
              ) {
                return entry;
              }
              changed = true;
              return {
                ...entry,
                display_name: agent.display_name,
                avatar_url: agent.avatar_url,
              };
            });
            return changed ? next : prev;
          });
          break;
        }
        case 'thread_updated': {
          const thread = event.data;
          if (!thread?.id) return;
          if (!activeProjectRef.current || thread.project_slug === activeProjectRef.current) {
            setThreads((prev) => upsertByKey(prev, thread, (x) => x.id));
          }
          break;
        }
        case 'thread_deleted': {
          const { project_slug, thread_id } = event.data;
          if (!thread_id) return;
          if (!activeProjectRef.current || project_slug === activeProjectRef.current) {
            const targetChannel = `thread:${thread_id}`;
            setThreads((prev) => prev.filter((x) => x.id !== thread_id));
            setMessages((prev) => {
              const next = prev.filter((m) => m.channel !== targetChannel);
              return next.length === prev.length ? prev : next;
            });
            setFollowedThreadIds((prev) =>
              prev.includes(thread_id) ? prev.filter((id) => id !== thread_id) : prev,
            );
          }
          break;
        }
        case 'typing_updated': {
          const payload = event.data;
          if (!payload?.project_slug || !payload.channel || !payload.agent_id) return;
          if (activeProjectRef.current && payload.project_slug !== activeProjectRef.current) return;
          setTypingIndicators((prev) => {
            const targetAgent = payload.agent_id.toLowerCase();
            const filtered = prev.filter(
              (ind) =>
                !(
                  ind.project_slug === payload.project_slug &&
                  ind.channel === payload.channel &&
                  ind.agent_id.toLowerCase() === targetAgent
                ),
            );
            if (!payload.typing || !payload.expires_at) {
              return filtered.length === prev.length ? prev : filtered;
            }
            const nextEntry: TypingIndicator = {
              project_slug: payload.project_slug,
              channel: payload.channel,
              agent_id: payload.agent_id,
              status: payload.status ?? null,
              expires_at: payload.expires_at,
            };
            return [...filtered, nextEntry];
          });
          break;
        }
        case 'session_updated': {
          const route = event.data;
          if (!route?.id) return;
          if (!activeProjectRef.current || route.project_slug === activeProjectRef.current) {
            setSessionRoutes((prev) => upsertByKey(prev, route, (x) => x.id));
          }
          break;
        }
        case 'approval_updated': {
          const approval = event.data;
          if (!approval?.id) return;
          if (activeProjectRef.current && approval.project_slug !== activeProjectRef.current) {
            return;
          }
          setApprovals((prev) => upsertByKey(prev, approval, (x) => x.id));
          if (approval.state === 'pending') {
            setPendingApprovals((prev) => upsertByKey(prev, approval, (x) => x.id));
            if (!pendingApprovalIdsRef.current.has(approval.id)) {
              pendingApprovalIdsRef.current.add(approval.id);
              setPendingApprovalsTotal((prev) =>
                Math.max(prev + 1, pendingApprovalIdsRef.current.size),
              );
            }
          } else {
            setPendingApprovals((prev) => {
              const next = prev.filter((a) => a.id !== approval.id);
              return next.length === prev.length ? prev : next;
            });
            const had = pendingApprovalIdsRef.current.delete(approval.id);
            if (had) {
              setPendingApprovalsTotal((prev) => Math.max(0, prev - 1));
            }
            const proj = activeProjectRef.current || undefined;
            const releaseReq = switchTrackerRef.current!.beginScopedRequest(proj || null);
            void api
              .getReleases(proj)
              .then((res) => {
                if (!switchTrackerRef.current!.isScopedRequestCurrent(releaseReq)) {
                  return;
                }
                if (typeof res.pending_approvals_total === 'number') {
                  setPendingApprovalsTotal(res.pending_approvals_total);
                }
              })
              .catch(() => {});
          }
          break;
        }
        case 'run_updated': {
          const run = event.data;
          if (!run?.id) return;
          if (activeProjectRef.current && run.project_slug !== activeProjectRef.current) return;
          setActiveRuns((prev) => mergeRunList(prev, [run]));
          break;
        }
        case 'run_event': {
          const payload = event.data;
          const ev = payload?.event;
          if (!ev?.run_id) return;
          setRunEventsByRunId((prev) => {
            const keep = new Set<string>(
              activeRunsRef.current.filter((r) => isRunActiveState(r.state)).map((r) => r.id),
            );
            if (inspectedRunIdRef.current) keep.add(inspectedRunIdRef.current);
            const merged = mergeRunEvents(prev[ev.run_id] ?? [], [ev]);
            return pruneRunEventBuckets(prev, ev.run_id, merged, keep);
          });
          break;
        }
        case 'milestone_updated': {
          const milestone = event.data;
          if (!milestone?.id) return;
          if (!activeProjectRef.current || milestone.project_slug === activeProjectRef.current) {
            setMilestones((prev) => sortMilestones(upsertByKey(prev, milestone, (m) => m.id)));
          }
          break;
        }
        case 'milestone_deleted': {
          const { project_slug, milestone_id } = event.data;
          if (!milestone_id) return;
          if (!activeProjectRef.current || project_slug === activeProjectRef.current) {
            setMilestones((prev) => prev.filter((m) => m.id !== milestone_id));
            setItems((prev) => {
              let changed = false;
              const next = prev.map((it) => {
                if (it.milestone_id === milestone_id) {
                  changed = true;
                  return { ...it, milestone_id: null };
                }
                return it;
              });
              return changed ? next : prev;
            });
          }
          break;
        }
        case 'verification_updated': {
          const run = event.data;
          if (!run?.id) return;
          if (!activeProjectRef.current || run.project_slug === activeProjectRef.current) {
            setVerifications((prev) => mergeVerifications(prev, [run]));
          }
          break;
        }
        case 'autopilot_updated': {
          const rule = event.data;
          if (!rule?.id) return;
          if (!activeProjectRef.current || rule.project_slug === activeProjectRef.current) {
            setAutopilots((prev) => upsertByKey(prev, rule, (r) => r.id));
          }
          break;
        }
        case 'autopilot_deleted': {
          const { project_slug, rule_id } = event.data;
          if (!rule_id) return;
          if (!activeProjectRef.current || project_slug === activeProjectRef.current) {
            setAutopilots((prev) => prev.filter((r) => r.id !== rule_id));
          }
          break;
        }
        case 'project_updated': {
          const updated = event.data;
          if (!updated?.slug) return;
          setProjects((prev) => upsertByKey(prev, updated, (p) => p.slug.toLowerCase()));
          break;
        }
        case 'build_leases_updated': {
          const snapshot = event.data;
          if (!snapshot) return;
          setBuildLeases((prev) => reconcileByJson(prev, snapshot));
          break;
        }
        case 'subagent_updated': {
          const subagent = event.data;
          if (!subagent?.id) return;
          if (activeProjectRef.current && subagent.project_slug !== activeProjectRef.current) return;
          setSubagents((prev) => reconcileByJson(prev, mergeSubagentList(prev, [subagent])));
          break;
        }
        case 'memory_updated':
        case 'memory_deleted': {
          setMemoryRevision((prev) => prev + 1);
          break;
        }
        case 'goal_updated':
        case 'goal_deleted':
        case 'goal_evidence_recorded': {
          setGoalsRevision((prev) => prev + 1);
          break;
        }
        case 'flow_updated':
        case 'flow_deleted':
        case 'flow_block_updated':
        case 'flow_draft_updated':
        case 'flow_proposal_updated':
        case 'flow_fixture_updated': {
          setFlowsRevision((prev) => prev + 1);
          break;
        }
        case 'flow_run_updated':
        case 'flow_step_event':
        case 'flow_step_event_recorded':
        case 'flow_step_trace_appended':
        case 'flow_step_updated': {
          setFlowsRevision((prev) => prev + 1);
          setLastFlowLiveEvent((prev) => ({
            type: event.type,
            data: (event.data ?? {}) as Record<string, unknown>,
            seq: (prev?.seq ?? 0) + 1,
          }));
          break;
        }
        case 'user_profile_updated': {
          const profile = event.data;
          if (!profile?.handle) return;
          const key = profile.handle.trim().toLowerCase();
          setCaller((prev) => {
            if (!prev || prev.agent_id.trim().toLowerCase() !== key) return prev;
            const nextDisplay = profile.display_name ?? null;
            const nextAvatar = profile.avatar_url ?? null;
            if (
              (prev.display_name ?? null) === nextDisplay &&
              (prev.avatar_url ?? null) === nextAvatar
            ) {
              return prev;
            }
            const next = { ...prev, display_name: nextDisplay, avatar_url: nextAvatar };
            callerRef.current = next;
            return next;
          });
          setProjectMembers((prev) => {
            let found = false;
            const next = prev.map((m) => {
              if (m.handle.trim().toLowerCase() !== key) return m;
              found = true;
              const fallbackName =
                m.handle.length > 0
                  ? `${m.handle.charAt(0).toUpperCase()}${m.handle.slice(1)}`
                  : m.handle;
              return {
                ...m,
                display_name: profile.display_name?.trim() || fallbackName,
                avatar_url: profile.avatar_url ?? null,
              };
            });
            return found ? next : prev;
          });
          break;
        }
      }
    },
    [api, refreshReviewSummaries],
  );

  // Live sync: Web authenticated fetch-stream SSE vs Native AppState-aware 2.5s incremental sync
  useEffect(() => {
    if (authPhase !== 'authenticated') return;

    if (Platform.OS === 'web') {
      const controller = startWebSseStream({
        serverUrl: serverUrlRef.current,
        projectSlug: activeProjectSlug,
        getLatestSeq: () => latestSeqRef.current,
        onStatus: (status) => {
          setConnectionState(status);
          if (status === 'live') {
            setLastSyncedAt(Date.now());
          }
        },
        onEvent: applyHubEvent,
        onUnauthorized: handleUnauthorized,
      });

      return () => {
        controller.stop();
      };
    }

    // Native iOS / Android: AppState-aware 2.5s incremental polling + periodic bootstrap reconciliation
    let cancelled = false;
    let inFlight = false;
    let tickCount = 0;
    let timer: ReturnType<typeof setInterval> | null = null;
    let resumeRetryTimer: ReturnType<typeof setTimeout> | null = null;
    let lastAppState: string = AppState.currentState ?? 'active';

    const runIncrementalSync = async (forceFull = false, retryOnResumeError = false) => {
      if (cancelled || inFlight || AppState.currentState === 'background') return;
      inFlight = true;
      tickCount += 1;
      try {
        if (forceFull || tickCount % 12 === 0) {
          const targetProject = activeProjectRef.current || undefined;
          const req = switchTrackerRef.current!.beginBootstrap(targetProject || null);
          const boot = await api.getBootstrap(targetProject);
          if (cancelled) return;
          const resolved = boot.active_project ?? boot.projects?.[0]?.slug ?? null;
          if (!switchTrackerRef.current!.commitBootstrap(req, resolved)) return;
          applyBootstrap(boot, { preserveOlder: true });
          setConnectionState((prev) => (prev === 'live' ? prev : 'live'));
        } else {
          const proj = activeProjectRef.current || undefined;
          const pollReq = switchTrackerRef.current!.beginScopedRequest(proj || null);
          const hasLiveRuns = activeRunsRef.current.some((r) => isRunActiveState(r.state));
          const hasActiveBuilds =
            (buildLeasesRef.current?.active.length ?? 0) > 0 ||
            (buildLeasesRef.current?.queued.length ?? 0) > 0;
          const hasActiveSubagents = subagentsRef.current.some((s) =>
            isSubagentActiveStatus(s.status),
          );
          const shouldPollRuns = hasLiveRuns || tickCount % 2 === 0;
          const shouldPollLeases = hasActiveBuilds || tickCount % 4 === 0;
          const shouldPollSubagents = hasActiveSubagents || shouldPollRuns;
          const [
            newMsgs,
            newReads,
            activeTyping,
            liveRunsRes,
            recentRunsRes,
            leasesRes,
            subagentsRes,
          ] = await Promise.all([
            api.listMessages({
              project: proj,
              since_seq: latestSeqRef.current,
              limit: 100,
            }),
            api.listMessageReads({
              project: proj,
              since: latestReadAtRef.current || undefined,
              limit: 200,
            }),
            api
              .listTyping({
                project: proj,
              })
              .catch(() => null),
            shouldPollRuns
              ? api.listRuns({ project: proj, active: true, limit: 50 }).catch(() => null)
              : Promise.resolve(null),
            shouldPollRuns
              ? api.listRuns({ project: proj, limit: 20 }).catch(() => null)
              : Promise.resolve(null),
            shouldPollLeases ? api.getBuildLeases().catch(() => null) : Promise.resolve(null),
            shouldPollSubagents
              ? api.listSubagents({ project: proj, limit: 50 }).catch(() => null)
              : Promise.resolve(null),
          ]);
          if (cancelled || !switchTrackerRef.current!.isScopedRequestCurrent(pollReq)) return;
          setConnectionState((prev) => (prev === 'live' ? prev : 'live'));
          if (leasesRes !== null) {
            setBuildLeases((prev) => reconcileByJson(prev, leasesRes));
          }
          if (subagentsRes !== null && (!proj || activeProjectRef.current === proj)) {
            setSubagents((prev) =>
              reconcileByJson(prev, sortSubagents(subagentsRes.subagents ?? [])),
            );
          }
          if (activeTyping !== null) {
            setTypingIndicators((prev) => pruneAndReconcileTyping(prev, activeTyping));
          }
          if (liveRunsRes !== null || recentRunsRes !== null) {
            const authActive =
              liveRunsRes?.runs ??
              (recentRunsRes?.runs ?? []).filter((r) => isRunActiveState(r.state));
            const authRecent = recentRunsRes?.runs ?? [];
            setActiveRuns((prev) =>
              reconcileByJson(
                prev,
                reconcileAuthoritativeRuns(
                  prev,
                  authActive,
                  authRecent,
                  proj ?? null,
                  MAX_CACHED_RUNS,
                ),
              ),
            );
          }
          if (newReads.length > 0) {
            for (const r of newReads) {
              if (r.read_at > latestReadAtRef.current) {
                latestReadAtRef.current = r.read_at;
              }
            }
            setMessages((prev) => mergeReadEvents(prev, newReads));
          }
          if (newMsgs.length > 0) {
            markSynced(false);
            for (const m of newMsgs) {
              applyHubEvent({ type: 'message_posted', data: m });
            }
          }
        }
      } catch (err) {
        if (cancelled) return;
        if (err instanceof ApiError && err.status === 401) {
          handleUnauthorized();
        } else {
          setConnectionState('reconnecting');
          if (retryOnResumeError && !resumeRetryTimer) {
            resumeRetryTimer = setTimeout(() => {
              resumeRetryTimer = null;
              void runIncrementalSync(true, false);
            }, 1400);
          }
        }
      } finally {
        inFlight = false;
      }
    };

    setConnectionState('live');
    void runIncrementalSync(false);
    timer = setInterval(() => {
      void runIncrementalSync(false);
    }, 2500);

    const sub = AppState.addEventListener('change', (nextState) => {
      const wasBg = lastAppState !== 'active';
      lastAppState = nextState;
      if (wasBg && nextState === 'active') {
        void runIncrementalSync(true, true);
      }
    });

    return () => {
      cancelled = true;
      if (timer) clearInterval(timer);
      if (resumeRetryTimer) clearTimeout(resumeRetryTimer);
      sub.remove();
    };
  }, [authPhase, activeProjectSlug, api, applyBootstrap, applyHubEvent, handleUnauthorized]);

  const signIn = useCallback(
    async ({ serverUrl: rawUrl, token: rawToken }: { serverUrl?: string; token: string }) => {
      setAuthError(null);
      const cleanToken = rawToken.trim();
      const targetUrl =
        Platform.OS === 'web'
          ? getDefaultServerUrl()
          : (rawUrl ?? '').trim().replace(/\/+$/, '');

      if (Platform.OS !== 'web' && !targetUrl) {
        throw new Error('Enter your Bridge server URL (e.g. https://host.ts.net)');
      }
      if (!cleanToken) {
        throw new Error('Paste your Bridge bearer token (starts with brg_)');
      }

      const attempt = ++authAttemptSeqRef.current;
      if (Platform.OS === 'web') {
        // Exchange bearer token for HttpOnly SameSite=Lax session cookie (zero localStorage!)
        await api.createSession(cleanToken, targetUrl);
        if (attempt !== authAttemptSeqRef.current) return;
        const boot = await api.getBootstrap(undefined, {
          skipAuthCallback: true,
          serverUrlOverride: targetUrl,
        });
        if (attempt !== authAttemptSeqRef.current) return;
        setServerUrl(targetUrl);
        serverUrlRef.current = targetUrl;
        switchTrackerRef.current!.resetSession();
        const req = switchTrackerRef.current!.beginBootstrap(null);
        switchTrackerRef.current!.commitBootstrap(
          req,
          boot.active_project ?? boot.projects?.[0]?.slug ?? null,
        );
        setLoading(false);
        applyBootstrap(boot);
        setAuthPhase('authenticated');
        showToast('Signed in to Bridge', 'success');
      } else {
        // Native iOS: verify token via /api/bootstrap then persist in expo-secure-store
        const boot = await api.getBootstrap(undefined, {
          skipAuthCallback: true,
          serverUrlOverride: targetUrl,
          tokenOverride: cleanToken,
        });
        if (attempt !== authAttemptSeqRef.current) return;
        await saveStoredCredentials({ serverUrl: targetUrl, token: cleanToken });
        if (attempt !== authAttemptSeqRef.current) return;
        setServerUrl(targetUrl);
        serverUrlRef.current = targetUrl;
        setToken(cleanToken);
        tokenRef.current = cleanToken;
        switchTrackerRef.current!.resetSession();
        const req = switchTrackerRef.current!.beginBootstrap(null);
        switchTrackerRef.current!.commitBootstrap(
          req,
          boot.active_project ?? boot.projects?.[0]?.slug ?? null,
        );
        setLoading(false);
        applyBootstrap(boot);
        setAuthPhase('authenticated');
        showToast('Connected to Bridge', 'success');
      }
    },
    [api, applyBootstrap, showToast],
  );

  const signOut = useCallback(async () => {
    authAttemptSeqRef.current += 1;
    switchTrackerRef.current!.resetSession();
    if (summaryRefreshTimerRef.current) {
      clearTimeout(summaryRefreshTimerRef.current);
      summaryRefreshTimerRef.current = null;
    }
    setLoading(false);
    setActiveProjectSlug('');
    activeProjectRef.current = '';
    if (Platform.OS !== 'web' && currentPushTokenRef.current) {
      const tok = currentPushTokenRef.current;
      currentPushTokenRef.current = null;
      await api.unregisterPushDevice(tok).catch(() => {});
    }
    if (Platform.OS === 'web') {
      await api.clearSession().catch(() => {});
    } else {
      await clearStoredCredentials(true);
      setToken('');
      tokenRef.current = '';
    }
    composerDrafts.clearAccount({
      serverUrl: serverUrlRef.current,
      account: callerRef.current?.agent_id ?? '',
    });
    setCaller(null);
    setBuildLeases(null);
    setSubagents([]);
    setTypingIndicators([]);
    setPushDevices([]);
    setAuthPhase('unauthenticated');
    setConnectionState('offline');
    void syncAppIconBadge(0);
    showToast('Signed out', 'info');
  }, [api, showToast]);

  const selectProject = useCallback(
    async (rawSlug: string) => {
      const slug = rawSlug.trim();
      if (!slug) return;
      const switchToken = switchTrackerRef.current!.beginProjectSwitch(slug);
      if (summaryRefreshTimerRef.current) {
        clearTimeout(summaryRefreshTimerRef.current);
        summaryRefreshTimerRef.current = null;
      }
      setLoading(true);
      setActiveProjectSlug(slug);
      activeProjectRef.current = slug;
      latestReadAtRef.current = '';
      pendingApprovalIdsRef.current = new Set();
      setProjectMembers([]);
      setItems([]);
      setMilestones([]);
      setReviewsByItem({});
      setReviewSummaries({});
      setLocks([]);
      setMessages([]);
      setThreads([]);
      setApprovals([]);
      setPendingApprovals([]);
      setPendingApprovalsTotal(0);
      setFollowedThreadIds([]);
      setCustomChannels([]);
      if (
        activeChannelRef.current !== 'general' &&
        activeChannelRef.current !== 'reviews' &&
        activeChannelRef.current !== 'merges'
      ) {
        setActiveChannelState('general');
        activeChannelRef.current = 'general';
      }
      setSessionRoutes([]);
      setActiveRuns([]);
      setSubagents([]);
      setAgentTelemetry([]);
      setFlowRuns([]);
      setOpenedFileAttachment(null);
      setUnreadByChannel({});
      setHasMoreByChannel({});
      setTypingIndicators([]);
      setVerifications([]);
      setAutopilots([]);
      setLoadingOlderChannel(null);
      await writePref(PROJECT_PREF_KEY, slug);
      if (!switchTrackerRef.current!.isSwitchCurrent(switchToken)) {
        return;
      }
      try {
        await refreshAll(slug);
      } catch (err) {
        if (switchTrackerRef.current!.isSwitchCurrent(switchToken)) {
          showToast(
            err instanceof Error ? err.message : `Failed to switch to ${slug}`,
            'danger',
          );
        }
      }
    },
    [refreshAll, showToast],
  );

  const hasMoreMessages = useCallback(
    (channel: string): boolean => {
      const slug = activeProjectRef.current;
      if (slug && projectHistoryExhausted[slug]) return false;
      const key = `${slug}:${channel}`;
      if (key in hasMoreByChannel) return Boolean(hasMoreByChannel[key]);
      return true;
    },
    [hasMoreByChannel, projectHistoryExhausted],
  );

  const loadOlderMessages = useCallback(
    async (channel: string): Promise<number> => {
      const slug = activeProjectRef.current || projects[0]?.slug || '';
      if (!slug || !channel) return 0;
      if (projectHistoryExhausted[slug]) return 0;

      const key = `${slug}:${channel}`;
      if (hasMoreByChannel[key] === false) return 0;
      if (loadingOlderRef.current.has(key)) return 0;

      let oldestSeq: number | undefined;
      for (const m of messagesRef.current) {
        if (m.project_slug === slug && m.channel === channel) {
          if (oldestSeq === undefined || m.seq < oldestSeq) {
            oldestSeq = m.seq;
          }
        }
      }
      if (oldestSeq !== undefined && oldestSeq <= 1) {
        setHasMoreByChannel((prev) => (prev[key] === false ? prev : { ...prev, [key]: false }));
        return 0;
      }

      loadingOlderRef.current.add(key);
      setLoadingOlderChannel(key);
      const req = switchTrackerRef.current!.beginScopedRequest(slug);
      try {
        const older = await api.listMessages({
          project: slug,
          channel,
          before_seq: oldestSeq,
          limit: OLDER_MESSAGES_PAGE_SIZE,
        });
        if (!switchTrackerRef.current!.isScopedRequestCurrent(req)) {
          return 0;
        }
        if (older.length > 0) {
          setMessages((prev) => mergeMessages(prev, older));
        }
        const maybeMore = older.length >= OLDER_MESSAGES_PAGE_SIZE;
        setHasMoreByChannel((prev) =>
          prev[key] === maybeMore ? prev : { ...prev, [key]: maybeMore },
        );
        return older.length;
      } catch {
        return 0;
      } finally {
        loadingOlderRef.current.delete(key);
        setLoadingOlderChannel((prev) => (prev === key ? null : prev));
      }
    },
    [api, hasMoreByChannel, projectHistoryExhausted, projects],
  );

  const loadMessagesAroundSeq = useCallback(
    async (channel: string, targetSeq: number): Promise<boolean> => {
      const slug = activeProjectRef.current || projects[0]?.slug || '';
      if (!slug || !channel || !Number.isFinite(targetSeq) || targetSeq <= 0) return false;

      const alreadyLoaded = messagesRef.current.some(
        (m) => m.project_slug === slug && m.channel === channel && m.seq === targetSeq,
      );
      if (alreadyLoaded) return true;

      const req = switchTrackerRef.current!.beginScopedRequest(slug);
      try {
        const [atAndBefore, after] = await Promise.all([
          api.listMessages({
            project: slug,
            channel,
            before_seq: targetSeq + 1,
            limit: OLDER_MESSAGES_PAGE_SIZE,
          }),
          api
            .listMessages({
              project: slug,
              channel,
              since_seq: targetSeq,
              limit: 20,
            })
            .catch(() => [] as Message[]),
        ]);
        if (!switchTrackerRef.current!.isScopedRequestCurrent(req)) {
          return false;
        }
        const combined = [...atAndBefore, ...after];
        if (combined.length > 0) {
          setMessages((prev) => mergeMessages(prev, combined));
        }
        return combined.some((m) => m.seq === targetSeq);
      } catch {
        return false;
      }
    },
    [api, projects],
  );

  const setActiveChannel = useCallback((channel: string) => {
    setActiveChannelState(channel);
    activeChannelRef.current = channel;
    setUnreadByChannel((prev) => {
      if (!prev[channel]) return prev;
      return { ...prev, [channel]: 0 };
    });
  }, []);

  const setViewingChatTab = useCallback((viewing: boolean) => {
    setViewingChatTabState(viewing);
    viewingChatRef.current = viewing;
    if (viewing) {
      const ch = activeChannelRef.current;
      setUnreadByChannel((prev) => {
        if (!prev[ch]) return prev;
        return { ...prev, [ch]: 0 };
      });
    }
  }, []);

  const postMessage = useCallback(
    async (channel: string, body: string, mirrorToDiscord = false) => {
      const slug = activeProjectRef.current || projects[0]?.slug;
      if (!slug) throw new Error('No active project selected');
      const posted = await api.postMessage({
        project_slug: slug,
        channel,
        body,
        mirror_to_discord: mirrorToDiscord,
      });
      applyHubEvent({ type: 'message_posted', data: posted });
      return posted;
    },
    [api, applyHubEvent, projects],
  );

  const pinMessage = useCallback(
    async (seq: number, pinned: boolean) => {
      const updated = await api.pinMessage(seq, pinned);
      applyHubEvent({ type: 'message_updated', data: updated });
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      showToast(updated.pinned ? 'Message pinned' : 'Message unpinned', 'info');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const sendMessageTo = useCallback(
    async (seq: number, targets: string[]) => {
      const res = await api.sendMessageTo(seq, targets);
      applyHubEvent({ type: 'message_updated', data: res.message });
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
      }
      const labels = res.targets.map((handle) => {
        if (handle.toLowerCase() === 'all') return 'everyone';
        const match = agents.find((a) => a.agent_id.toLowerCase() === handle.toLowerCase());
        return match?.display_name || `@${handle}`;
      });
      showToast(
        labels.length > 0 ? `Sent to ${labels.join(', ')}` : 'Sent to agents',
        'success',
      );
      return res;
    },
    [agents, api, applyHubEvent, showToast],
  );

  const sendThreadTo = useCallback(
    async (threadId: string, targets: string[]) => {
      const res = await api.sendThreadTo(threadId, targets);
      applyHubEvent({ type: 'message_updated', data: res.message });
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
      }
      const labels = res.targets.map((handle) => {
        if (handle.toLowerCase() === 'all') return 'everyone';
        const match = agents.find((a) => a.agent_id.toLowerCase() === handle.toLowerCase());
        return match?.display_name || `@${handle}`;
      });
      showToast(
        labels.length > 0 ? `Sent to ${labels.join(', ')}` : 'Sent to agents',
        'success',
      );
      return res;
    },
    [agents, api, applyHubEvent, showToast],
  );

  const ackMessages = useCallback(
    async (seqs: number[]) => {
      const me = callerRef.current?.agent_id?.toLowerCase();
      if (!me || seqs.length === 0) return;

      const bySeq = new Map<number, Message>();
      for (const m of messagesRef.current) bySeq.set(m.seq, m);

      const pending: number[] = [];
      for (const seq of seqs) {
        if (seq <= 0 || ackedSeqsRef.current.has(seq)) continue;
        const msg = bySeq.get(seq);
        if (msg) {
          if (msg.author_id.toLowerCase() === me) {
            ackedSeqsRef.current.add(seq);
            continue;
          }
          if (msg.reads?.some((r) => r.reader_id.toLowerCase() === me)) {
            ackedSeqsRef.current.add(seq);
            continue;
          }
        }
        ackedSeqsRef.current.add(seq);
        pending.push(seq);
      }
      if (pending.length === 0) return;

      try {
        const res = await api.ackMessages(pending);
        if (res.messages && res.messages.length > 0) {
          setMessages((prev) => mergeMessages(prev, res.messages));
        }
      } catch {
        for (const seq of pending) {
          ackedSeqsRef.current.delete(seq);
        }
      }
    },
    [api],
  );

  // Automatically prune expired typing indicators right when the earliest TTL elapses (zero idle timers!)
  useEffect(() => {
    if (typingIndicators.length === 0) return undefined;
    const nowMs = Date.now();
    let earliestMs = Number.POSITIVE_INFINITY;
    for (const ind of typingIndicators) {
      const exp = Date.parse(ind.expires_at);
      if (!Number.isFinite(exp) || exp <= nowMs) {
        earliestMs = nowMs;
        break;
      }
      if (exp < earliestMs) earliestMs = exp;
    }
    const delay = Math.max(80, earliestMs - nowMs + 80);
    const timer = setTimeout(() => {
      setTypingIndicators((prev) => pruneAndReconcileTyping(prev, prev, Date.now()));
    }, delay);
    return () => clearTimeout(timer);
  }, [typingIndicators]);

  const setTyping = useCallback(
    (channel: string, typing: boolean, status?: string, ttlSecs?: number) => {
      const slug = activeProjectRef.current;
      if (!slug || !channel || !callerRef.current?.agent_id) return;
      void api
        .setTyping({
          project_slug: slug,
          channel,
          typing,
          status,
          ttl_secs: ttlSecs,
        })
        .catch(() => {
          // Typing indicators are best-effort ephemeral signals; ignore transient errors.
        });
    },
    [api],
  );

  const uploadAttachment = useCallback(
    async (payload: { filename: string; content_type?: string; data_base64: string }) => {
      const slug = activeProjectRef.current || projects[0]?.slug || 'default';
      return api.uploadAttachment({
        project_slug: slug,
        ...payload,
      });
    },
    [api, projects],
  );

  const updateMyProfileAction = useCallback(
    async (payload: UpdateMyProfileInput): Promise<UserProfile> => {
      const updated = await api.updateMyProfile(payload);
      applyHubEvent({ type: 'user_profile_updated', data: updated });
      showToast('Profile updated', 'success');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const createThread = useCallback(
    async (payload: {
      projectSlug?: string;
      title: string;
      body: string;
      category: string;
      tags: string[];
      pinned?: boolean;
      silentToast?: boolean;
    }) => {
      const { projectSlug, silentToast, ...rest } = payload;
      const slug = projectSlug?.trim() || activeProjectRef.current || projects[0]?.slug;
      if (!slug) throw new Error('No active project selected');
      const created = await api.createThread({
        project_slug: slug,
        ...rest,
      });
      applyHubEvent({ type: 'thread_updated', data: created });
      if (!silentToast) {
        showToast('Thread created', 'success');
      }
      return created;
    },
    [api, applyHubEvent, projects, showToast],
  );

  const createChannelAction = useCallback(
    async (rawName: string) => {
      const slug = activeProjectRef.current || projects[0]?.slug;
      if (!slug) throw new Error('No active project selected');
      const created = await api.createChannel(slug, rawName);
      setCustomChannels((prev) =>
        prev.includes(created.name) ? prev : [...prev, created.name],
      );
      setActiveChannelState(created.name);
      activeChannelRef.current = created.name;
      showToast(`Created #${created.name}`, 'success');
      return created;
    },
    [api, projects, showToast],
  );

  const refreshNotificationSettings = useCallback(async () => {
    try {
      const res = await api.getNotificationPrefs();
      setNotificationPrefs(res.prefs);
      setApnsStatus(res.apns);
      setPushDevices(res.devices ?? []);
    } catch {
      // Non-fatal; Settings screen can retry.
    }
  }, [api]);

  const updateNotificationPrefsAction = useCallback(
    async (
      patch: Partial<
        Pick<
          NotificationPreferences,
          'enabled' | 'direct_mentions' | 'followed_threads' | 'prs_merged' | 'needs_you'
        >
      >,
    ) => {
      const res = await api.updateNotificationPrefs(patch);
      setNotificationPrefs(res.prefs);
      setApnsStatus(res.apns);
      setPushDevices(res.devices ?? []);
      if (Platform.OS === 'ios') {
        void Haptics.selectionAsync();
      }
      return res.prefs;
    },
    [api],
  );

  const enableDevicePushNotifications = useCallback(
    async (promptIfNeeded = true) => {
      const result = await fetchNativePushRegistration(promptIfNeeded);
      if (!result.registration) {
        return {
          permission: result.permission,
          registered: false,
          error: result.error,
        };
      }
      try {
        await api.registerPushDevice(result.registration);
        currentPushTokenRef.current = result.registration.device_token;
        await refreshNotificationSettings();
        if (Platform.OS === 'ios') {
          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
        }
        return { permission: result.permission, registered: true };
      } catch (err) {
        return {
          permission: result.permission,
          registered: false,
          error: err instanceof Error ? err.message : 'Failed to register push token on Hub',
        };
      }
    },
    [api, refreshNotificationSettings],
  );

  const sendTestPushAction = useCallback(async () => {
    const report = await api.sendTestPush();
    if (report.sent > 0) {
      showToast(`Test push delivered to ${report.sent} device(s)`, 'success');
    } else if (!report.apns_configured) {
      showToast('Hub APNs key not configured yet', 'warning');
    } else {
      showToast(report.details[0] || 'Push delivery failed', 'danger');
    }
    return report;
  }, [api, showToast]);

  // Silently refresh iOS APNs token registration after sign-in when permission is already granted.
  useEffect(() => {
    if (authPhase !== 'authenticated' || Platform.OS === 'web') return;
    void enableDevicePushNotifications(false);
  }, [authPhase, enableDevicePushNotifications]);

  // Keep iOS Home Screen icon badge synced with pending approvals / decisions needing the owner.
  useEffect(() => {
    if (authPhase !== 'authenticated' || Platform.OS === 'web') return;
    void syncAppIconBadge(pendingApprovalsTotal);
  }, [authPhase, pendingApprovalsTotal]);

  const updateThread = useCallback(
    async (
      id: string,
      patch: {
        pinned?: boolean;
        locked?: boolean;
        archived?: boolean;
        wake_mode?: ThreadWakeMode;
      },
    ) => {
      const updated = await api.updateThread(id, patch);
      applyHubEvent({ type: 'thread_updated', data: updated });
      return updated;
    },
    [api, applyHubEvent],
  );

  const deleteThread = useCallback(
    async (id: string) => {
      const existing = threadsRef.current.find((t) => t.id === id);
      await api.deleteThread(id);
      applyHubEvent({
        type: 'thread_deleted',
        data: {
          project_slug: existing?.project_slug || activeProjectRef.current || '',
          thread_id: id,
        },
      });
    },
    [api, applyHubEvent],
  );

  const syncGitHub = useCallback(
    async (projectSlug?: string) => {
      const slug = (projectSlug ?? activeProjectRef.current)?.trim();
      if (!slug) return;
      setSyncingGitHub(true);
      try {
        const report = await api.syncGitHub(slug);
        const syncedCount = Number(report?.synced ?? 0);
        await refreshAll(activeProjectRef.current || slug);
        showToast(
          syncedCount > 0 ? `Synced ${syncedCount} GitHub PRs` : 'GitHub PRs up to date',
          'success',
        );
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'GitHub sync failed', 'danger');
      } finally {
        setSyncingGitHub(false);
      }
    },
    [api, refreshAll, showToast],
  );

  const upsertProjectAction = useCallback(
    async (payload: UpsertProjectInput) => {
      const saved = await api.upsertProject(payload);
      setProjects((prev) => upsertByKey(prev, saved, (p) => p.slug.toLowerCase()));
      showToast(`Saved project "${saved.name}"`, 'success');
      return saved;
    },
    [api, showToast],
  );

  const setProjectIconAction = useCallback(
    async (slug: string, payload: SetProjectIconInput) => {
      const updated = await api.setProjectIcon(slug, payload);
      setProjects((prev) => upsertByKey(prev, updated, (p) => p.slug.toLowerCase()));
      showToast(
        payload.remove_icon
          ? `Removed custom icon for "${updated.name}"`
          : `Updated icon for "${updated.name}"`,
        'success',
      );
      return updated;
    },
    [api, showToast],
  );

  const setAgentAvatarAction = useCallback(
    async (agentId: string, payload: SetAgentAvatarInput) => {
      const updated = await api.setAgentAvatar(agentId, payload);
      setAgents((prev) => upsertByKey(prev, updated, (a) => a.agent_id.toLowerCase()));
      setAgentTelemetry((prev) =>
        prev.map((entry) =>
          entry.agent_id.toLowerCase() === updated.agent_id.toLowerCase()
            ? { ...entry, display_name: updated.display_name, avatar_url: updated.avatar_url }
            : entry,
        ),
      );
      const label = updated.display_name || updated.agent_id;
      showToast(
        payload.remove_avatar
          ? `Removed custom avatar for "${label}"`
          : `Updated avatar for "${label}"`,
        'success',
      );
      return updated;
    },
    [api, showToast],
  );

  const getGithubRepoOptionsAction = useCallback(async () => {
    return api.getGithubRepoOptions();
  }, [api]);

  const createProjectWithGithubRepoAction = useCallback(
    async (payload: CreateGithubRepoProjectInput) => {
      const res = await api.createProjectWithGithubRepo(payload);
      setProjects((prev) => upsertByKey(prev, res.project, (p) => p.slug.toLowerCase()));
      if (res.clone_error) {
        showToast(
          `Created ${res.repo.full_name}, but local clone failed: ${res.clone_error}`,
          'warning',
        );
      } else if (res.dispatch_error) {
        showToast(
          `Created ${res.repo.full_name}, but agent routing needs setup: ${res.dispatch_error}`,
          'warning',
        );
      } else if (res.dispatch_enrolled) {
        showToast(
          `Created ${res.repo.full_name} & enabled agents for "${res.project.name}"`,
          'success',
        );
      } else {
        showToast(`Created ${res.repo.full_name} & project "${res.project.name}"`, 'success');
      }
      return res;
    },
    [api, showToast],
  );

  const createItemAction = useCallback(
    async (payload: {
      title: string;
      kind: ItemKind;
      priority?: Priority;
      status?: ItemStatus;
      description?: string;
      parent_id?: string;
      blocked_by?: string[];
      acceptance_criteria?: { id?: string; text: string; done?: boolean; proof?: string }[];
      milestone_id?: string;
    }) => {
      const slug = activeProjectRef.current || 'bridge';
      const created = await api.createItem({
        project_slug: slug,
        ...payload,
      });
      applyHubEvent({ type: 'item_updated', data: created });
      showToast(`Created ${created.kind}: ${created.title}`, 'success');
      return created;
    },
    [api, applyHubEvent, showToast],
  );

  const updateItemAction = useCallback(
    async (
      id: string,
      patch: {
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
      },
    ) => {
      const updated = await api.updateItem(id, patch);
      applyHubEvent({ type: 'item_updated', data: updated });
      return updated;
    },
    [api, applyHubEvent],
  );

  const deleteItemAction = useCallback(
    async (id: string) => {
      const existing = items.find((x) => x.id === id);
      await api.deleteItem(id);
      applyHubEvent({
        type: 'item_deleted',
        data: {
          project_slug: existing?.project_slug || activeProjectRef.current || '',
          item_id: id,
        },
      });
    },
    [api, applyHubEvent, items],
  );

  const createMilestoneAction = useCallback(
    async (payload: CreateMilestoneInput) => {
      const slug = activeProjectRef.current || 'bridge';
      const created = await api.createMilestone(slug, payload);
      applyHubEvent({ type: 'milestone_updated', data: created });
      showToast(`Created milestone: ${created.title}`, 'success');
      return created;
    },
    [api, applyHubEvent, showToast],
  );

  const updateMilestoneAction = useCallback(
    async (id: string, patch: UpdateMilestoneInput) => {
      const updated = await api.updateMilestone(id, patch);
      applyHubEvent({ type: 'milestone_updated', data: updated });
      showToast(`Updated milestone: ${updated.title}`, 'success');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const deleteMilestoneAction = useCallback(
    async (id: string) => {
      const slug = activeProjectRef.current || '';
      const res = await api.deleteMilestone(id);
      applyHubEvent({
        type: 'milestone_deleted',
        data: { project_slug: slug, milestone_id: res.milestone_id || id },
      });
      showToast(
        res.unscheduled_items > 0
          ? `Deleted milestone (${res.unscheduled_items} item${res.unscheduled_items === 1 ? '' : 's'} moved to Unscheduled)`
          : 'Deleted milestone',
        'info',
      );
      return { unscheduled_items: res.unscheduled_items };
    },
    [api, applyHubEvent, showToast],
  );

  const claimItem = useCallback(
    async (id: string, note?: string) => {
      const updated = await api.claimItem(id, { note });
      applyHubEvent({ type: 'item_updated', data: updated });
      showToast('Claimed item', 'success');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const releaseItem = useCallback(
    async (id: string, nextStatus?: ItemStatus) => {
      const updated = await api.releaseItem(id, { next_status: nextStatus });
      applyHubEvent({ type: 'item_updated', data: updated });
      showToast('Released claim', 'info');
      return updated;
    },
    [api, applyHubEvent, showToast],
  );

  const updateItemStatus = useCallback(
    async (id: string, status: ItemStatus) => {
      const updated = await api.updateItem(id, { status });
      applyHubEvent({ type: 'item_updated', data: updated });
      return updated;
    },
    [api, applyHubEvent],
  );

  const submitReview = useCallback(
    async (
      itemId: string,
      payload: {
        head_sha: string;
        verdict: ReviewVerdict;
        summary: string;
        findings?: ReviewFinding[];
        post_to_github?: boolean;
      },
    ) => {
      const res = await api.submitReview(itemId, payload);
      applyHubEvent({ type: 'review_submitted', data: res.review });
      if (res.item) {
        applyHubEvent({ type: 'item_updated', data: res.item });
      }
      showToast('Review submitted', 'success');
    },
    [api, applyHubEvent, showToast],
  );

  const setThreadFollowAction = useCallback(
    async (threadId: string, following: boolean) => {
      const res = await api.setThreadFollow(threadId, following);
      setFollowedThreadIds((prev) => {
        const without = prev.filter((id) => id !== threadId);
        return res.following ? [threadId, ...without] : without;
      });
      showToast(res.following ? 'Following thread' : 'Unfollowed thread', 'info');
      return res.following;
    },
    [api, showToast],
  );

  const failedApprovalIdsRef = useRef<Map<string, number>>(new Map());
  const inflightApprovalChannelsRef = useRef<Set<string>>(new Set());

  const loadChannelApprovalsAction = useCallback(
    async (channel: string, projectOverride?: string): Promise<ApprovalRequest[]> => {
      const cleanChannel = channel.trim();
      const slug = (projectOverride ?? activeProjectRef.current)?.trim();
      if (!cleanChannel || !slug) return [];
      const key = `${slug}:${cleanChannel}`;
      if (inflightApprovalChannelsRef.current.has(key)) return [];
      inflightApprovalChannelsRef.current.add(key);
      const req = switchTrackerRef.current!.beginScopedRequest(slug);
      try {
        const fetched = await api.listApprovals({
          project: slug,
          channel: cleanChannel,
          limit: 200,
        });
        if (fetched.length > 0 && switchTrackerRef.current!.isScopedRequestCurrent(req)) {
          setApprovals((prev) => {
            let next = prev;
            for (const apr of fetched) {
              next = upsertByKey(next, apr, (a) => a.id);
            }
            return next;
          });
        }
        return fetched;
      } catch {
        // Older hubs without `?channel=` or transient errors fall back gracefully.
        return [];
      } finally {
        inflightApprovalChannelsRef.current.delete(key);
      }
    },
    [api],
  );

  const loadApprovalByIdAction = useCallback(
    async (id: string): Promise<ApprovalRequest | null> => {
      const normalized = id.trim().toLowerCase();
      if (!normalized) return null;
      const blockedUntil = failedApprovalIdsRef.current.get(normalized);
      if (blockedUntil !== undefined && Date.now() < blockedUntil) {
        return null;
      }
      const req = switchTrackerRef.current!.beginScopedRequest(activeProjectRef.current || null);
      try {
        const fetched = await api.getApproval(id.trim());
        failedApprovalIdsRef.current.delete(normalized);
        if (
          switchTrackerRef.current!.isScopedRequestCurrent(req) &&
          (!activeProjectRef.current || fetched.project_slug === activeProjectRef.current)
        ) {
          setApprovals((prev) => upsertByKey(prev, fetched, (a) => a.id));
        }
        return fetched;
      } catch (err) {
        // Permanently memoize 404/403 for this session, while transiently backing off network/5xx blips.
        const isPermanent = err instanceof ApiError && (err.status === 404 || err.status === 403);
        failedApprovalIdsRef.current.set(
          normalized,
          isPermanent ? Number.POSITIVE_INFINITY : Date.now() + TRANSIENT_APPROVAL_BACKOFF_MS,
        );
        return null;
      }
    },
    [api],
  );

  const decideApprovalAction = useCallback(
    async (
      id: string,
      decisionOrInput: string | DecideApprovalInput,
      note?: string,
    ) => {
      try {
        const res = await api.decideApproval(id, decisionOrInput, note);
        applyHubEvent({ type: 'approval_updated', data: res.approval });
        if (res.applied_project_settings) {
          void api
            .listProjectDispatchSettings()
            .then((rows) => {
              if (rows) setProjectDispatchSettings(rows);
            })
            .catch(() => {});
        }
        if (Platform.OS === 'ios') {
          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
        }
        showToast(
          res.applied_project_settings
            ? 'Saved to project settings · resuming agent'
            : `Decision recorded: ${res.approval.decision ?? res.approval.state}`,
          'success',
        );
        return res.approval;
      } catch (err) {
        // Reconcile immediately if the card was already decided/expired elsewhere.
        const targetProject = activeProjectRef.current || undefined;
        const req = switchTrackerRef.current!.beginBootstrap(targetProject || null);
        void api
          .getBootstrap(targetProject)
          .then((boot) => {
            const resolved = boot.active_project ?? boot.projects?.[0]?.slug ?? null;
            if (!switchTrackerRef.current!.commitBootstrap(req, resolved)) return;
            applyBootstrap(boot, { preserveOlder: true });
          })
          .catch(() => {});
        throw err;
      }
    },
    [api, applyBootstrap, applyHubEvent, showToast],
  );

  const cancelApprovalAction = useCallback(
    async (id: string) => {
      try {
        const updated = await api.cancelApproval(id);
        applyHubEvent({ type: 'approval_updated', data: updated });
        if (Platform.OS === 'ios') {
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
        }
        showToast('Approval request cancelled', 'info');
        return updated;
      } catch (err) {
        const targetProject = activeProjectRef.current || undefined;
        const req = switchTrackerRef.current!.beginBootstrap(targetProject || null);
        void api
          .getBootstrap(targetProject)
          .then((boot) => {
            const resolved = boot.active_project ?? boot.projects?.[0]?.slug ?? null;
            if (!switchTrackerRef.current!.commitBootstrap(req, resolved)) return;
            applyBootstrap(boot, { preserveOlder: true });
          })
          .catch(() => {});
        throw err;
      }
    },
    [api, applyBootstrap, applyHubEvent, showToast],
  );

  const setDispatchPausedAction = useCallback(
    async (paused: boolean) => {
      const updated = await api.setDispatchPaused(paused);
      setDispatchControl(updated);
      showToast(paused ? 'Auto-routing dispatcher paused' : 'Auto-routing dispatcher resumed', 'info');
      return updated;
    },
    [api, showToast],
  );

  const getWorkQueueAction = useCallback(
    (projectSlug?: string) => {
      const slug = (projectSlug ?? activeProjectRef.current).trim();
      if (!slug) return Promise.reject(new Error('No active project selected'));
      return api.getWorkQueue(slug);
    },
    [api],
  );

  const setWorkQueueShiftAction = useCallback(
    (stopAt: string | null, projectSlug?: string) => {
      const slug = (projectSlug ?? activeProjectRef.current).trim();
      if (!slug) return Promise.reject(new Error('No active project selected'));
      return stopAt ? api.startWorkQueue(slug, stopAt) : api.stopWorkQueue(slug);
    },
    [api],
  );

  const setWorkQueueAgentOptInAction = useCallback(
    (agentId: string, optedIn: boolean, projectSlug?: string) => {
      const slug = (projectSlug ?? activeProjectRef.current).trim();
      if (!slug) return Promise.reject(new Error('No active project selected'));
      return api.setWorkQueueAgentOptIn(slug, agentId, optedIn);
    },
    [api],
  );

  const resetSessionRouteAction = useCallback(
    async (routeId: string) => {
      const updated = await api.resetSessionRoute(routeId);
      setSessionRoutes((prev) => upsertByKey(prev, updated, (x) => x.id));
      showToast('Session reset and ready for next mention', 'success');
      return updated;
    },
    [api, showToast],
  );

  const openRunInspector = useCallback((runId: string) => {
    setInspectedRunId(runId);
    setInspectedRunNonce((n) => n + 1);
  }, []);

  const closeRunInspector = useCallback(() => {
    setInspectedRunId(null);
  }, []);

  const openFileAttachment = useCallback((target: OpenedFileAttachment) => {
    setOpenedFileAttachment(target);
  }, []);

  const closeFileAttachment = useCallback(() => {
    setOpenedFileAttachment(null);
  }, []);

  const listRunsAction = useCallback(
    async (params?: {
      project?: string;
      scope_key?: string;
      agent_id?: string;
      state?: DispatchRunState;
      active?: boolean;
      limit?: number;
    }) => {
      const req = switchTrackerRef.current!.beginScopedRequest(params?.project ?? null);
      const res = await api.listRuns(params);
      const runs = res.runs ?? [];
      if (!switchTrackerRef.current!.isScopedRequestCurrent(req)) {
        return runs;
      }
      const isUnscopedActiveQuery =
        Boolean(params?.active) && !params?.scope_key && !params?.agent_id && !params?.state;
      const isUnscopedAllQuery =
        !params?.active && !params?.scope_key && !params?.agent_id && !params?.state;
      if (isUnscopedActiveQuery) {
        setActiveRuns((prev) =>
          reconcileByJson(
            prev,
            reconcileAuthoritativeRuns(prev, runs, [], params?.project ?? null, MAX_CACHED_RUNS),
          ),
        );
      } else if (isUnscopedAllQuery) {
        const limit = params?.limit ?? 50;
        if (runs.length < limit) {
          setActiveRuns((prev) =>
            reconcileByJson(
              prev,
              reconcileAuthoritativeRuns(
                prev,
                runs.filter((r) => isRunActiveState(r.state)),
                runs,
                params?.project ?? null,
                MAX_CACHED_RUNS,
              ),
            ),
          );
        } else if (runs.length > 0) {
          setActiveRuns((prev) => mergeRunList(prev, runs));
        }
      } else if (runs.length > 0) {
        setActiveRuns((prev) => mergeRunList(prev, runs));
      }
      return runs;
    },
    [api],
  );

  const fetchRunDetailAction = useCallback(
    async (runId: string, params?: { after_seq?: number; limit?: number }) => {
      const detail = await api.getRun(runId, params);
      setActiveRuns((prev) => mergeRunList(prev, [detail.run]));
      if (detail.events.length > 0) {
        setRunEventsByRunId((prev) => {
          const keep = new Set<string>(
            activeRunsRef.current.filter((r) => isRunActiveState(r.state)).map((r) => r.id),
          );
          keep.add(detail.run.id);
          if (inspectedRunIdRef.current) keep.add(inspectedRunIdRef.current);
          const merged = mergeRunEvents(prev[detail.run.id] ?? [], detail.events);
          return pruneRunEventBuckets(prev, detail.run.id, merged, keep);
        });
      }
      return detail;
    },
    [api],
  );

  const cancelRunAction = useCallback(
    async (runId: string) => {
      const res = await api.cancelRun(runId);
      setActiveRuns((prev) => mergeRunList(prev, [res.run]));
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium);
      }
      showToast('Cancel requested — stopping run…', 'info');
      return res.run;
    },
    [api, showToast],
  );

  const steerRunAction = useCallback(
    async (runId: string, text: string, mode: SteerMode) => {
      const res = await api.steerRun(runId, { text, mode });
      const updates = res.queued_run ? [res.run, res.queued_run] : [res.run];
      setActiveRuns((prev) => mergeRunList(prev, updates));
      if (res.message) {
        setMessages((prev) => mergeMessages(prev, [res.message!]));
      }
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
      }
      showToast(
        mode === 'interrupt'
          ? 'Interrupting run with your steering note…'
          : 'Steering note queued for next turn',
        'success',
      );
      return res.run;
    },
    [api, showToast],
  );

  const getAgentStatsAction = useCallback(
    async (agentId: string, days = 7) => {
      return api.getAgentStats(agentId, days);
    },
    [api],
  );

  const loadVerificationsAction = useCallback(
    async (params?: {
      project_slug?: string;
      sha?: string;
      suite?: string;
      limit?: number;
    }): Promise<VerificationRun[]> => {
      const slug = (params?.project_slug ?? activeProjectRef.current)?.trim();
      if (!slug) return [];
      const req = switchTrackerRef.current!.beginScopedRequest(slug);
      try {
        const fetched = await api.listVerifications({
          project_slug: slug,
          sha: params?.sha,
          suite: params?.suite,
          limit: params?.limit ?? 100,
        });
        if (fetched.length > 0 && switchTrackerRef.current!.isScopedRequestCurrent(req)) {
          setVerifications((prev) => mergeVerifications(prev, fetched));
        }
        return fetched;
      } catch {
        return [];
      }
    },
    [api],
  );

  const triggerVerificationsAction = useCallback(
    async (payload: {
      project_slug?: string;
      sha: string;
      suites?: string[];
      force?: boolean;
    }): Promise<TriggerVerificationsResponse> => {
      const slug = (payload.project_slug ?? activeProjectRef.current)?.trim();
      if (!slug) throw new Error('No active project selected');
      const res = await api.triggerVerifications({
        project_slug: slug,
        sha: payload.sha,
        suites: payload.suites,
        force: payload.force,
      });
      const combined = [...(res.started ?? []), ...(res.reused ?? [])];
      if (combined.length > 0) {
        setVerifications((prev) => mergeVerifications(prev, combined));
      }
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      const startedCount = res.started?.length ?? 0;
      const reusedCount = res.reused?.length ?? 0;
      showToast(
        startedCount > 0
          ? `Started ${startedCount} hub verification ${startedCount === 1 ? 'suite' : 'suites'}`
          : reusedCount > 0
            ? `Reused ${reusedCount} passing/active ${reusedCount === 1 ? 'suite' : 'suites'}`
            : 'Verification request accepted',
        'success',
      );
      return res;
    },
    [api, showToast],
  );

  const loadAutopilotsAction = useCallback(
    async (projectOverride?: string): Promise<AutopilotRule[]> => {
      const slug = (projectOverride ?? activeProjectRef.current)?.trim();
      if (!slug) return [];
      const req = switchTrackerRef.current!.beginScopedRequest(slug);
      try {
        const fetched = await api.listAutopilots(slug);
        if (switchTrackerRef.current!.isScopedRequestCurrent(req)) {
          setAutopilots((prev) => reconcileByJson(prev, fetched));
        }
        return fetched;
      } catch {
        // Older hub without /api/autopilots falls back cleanly.
        return [];
      }
    },
    [api],
  );

  const loadAutopilotRecipesAction = useCallback(
    async (projectOverride?: string): Promise<AutopilotRecipeCatalog | null> => {
      const slug = (projectOverride ?? activeProjectRef.current)?.trim();
      if (!slug) return null;
      try {
        return await api.listAutopilotRecipes(slug);
      } catch {
        // Older hub without /api/autopilots/recipes falls back to built-in recipes.
        return null;
      }
    },
    [api],
  );

  const onboardAutopilotsAction = useCallback(
    async (options?: {
      project_slug?: string;
      recipe_keys?: string[];
      include_workflow_defaults?: boolean;
    }): Promise<OnboardAutopilotsResponse> => {
      const slug = (options?.project_slug ?? activeProjectRef.current)?.trim();
      if (!slug) throw new Error('No active project selected');
      const res = await api.onboardAutopilots({
        project_slug: slug,
        recipe_keys: options?.recipe_keys,
        include_workflow_defaults: options?.include_workflow_defaults,
      });
      if (res.created.length > 0) {
        setAutopilots((prev) => {
          let next = prev;
          for (const rule of res.created) {
            next = upsertByKey(next, rule, (r) => r.id);
          }
          return next;
        });
        if (Platform.OS === 'ios') {
          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
        }
        showToast(
          `Onboarded ${res.created.length} autopilot${res.created.length === 1 ? '' : 's'}`,
          'success',
        );
      } else {
        showToast('All recommended autopilots are already enabled', 'info');
      }
      return res;
    },
    [api, showToast],
  );

  const createAutopilotAction = useCallback(
    async (
      payload: Omit<CreateAutopilotRuleInput, 'project_slug'> & { project_slug?: string },
    ): Promise<AutopilotRule> => {
      const slug = (payload.project_slug ?? activeProjectRef.current)?.trim();
      if (!slug) throw new Error('No active project selected');
      const created = await api.createAutopilot({ ...payload, project_slug: slug });
      setAutopilots((prev) => upsertByKey(prev, created, (r) => r.id));
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
      }
      showToast(`Created autopilot "${created.name}"`, 'success');
      return created;
    },
    [api, showToast],
  );

  const updateAutopilotAction = useCallback(
    async (id: string, patch: UpdateAutopilotRuleInput): Promise<AutopilotRule> => {
      const updated = await api.updateAutopilot(id, patch);
      setAutopilots((prev) => upsertByKey(prev, updated, (r) => r.id));
      if (Platform.OS === 'ios') {
        void Haptics.selectionAsync();
      }
      return updated;
    },
    [api],
  );

  const deleteAutopilotAction = useCallback(
    async (id: string): Promise<void> => {
      await api.deleteAutopilot(id);
      setAutopilots((prev) => prev.filter((r) => r.id !== id));
      showToast('Deleted autopilot rule', 'info');
    },
    [api, showToast],
  );

  const runAutopilotNowAction = useCallback(
    async (id: string): Promise<{ run: AutopilotRun; rule: AutopilotRule }> => {
      const res = await api.runAutopilotNow(id);
      setAutopilots((prev) => upsertByKey(prev, res.rule, (r) => r.id));
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      showToast(
        res.run.summary || `Autopilot finished (${res.run.outcome})`,
        res.run.outcome === 'fired'
          ? 'success'
          : res.run.outcome === 'error'
            ? 'danger'
            : 'warning',
      );
      return res;
    },
    [api, showToast],
  );

  const listAutopilotRunsAction = useCallback(
    async (id: string, limit = 25): Promise<AutopilotRun[]> => {
      return api.listAutopilotRuns(id, limit);
    },
    [api],
  );

  const updateAgentDispatchSettingsAction = useCallback(
    async (
      agentId: string,
      patch: Partial<
        Pick<
          AgentDispatchSettings,
          | 'enabled'
          | 'max_concurrent'
          | 'daily_turn_cap'
          | 'turn_timeout_secs'
          | 'max_agent_bounces'
          | 'rotate_after_turns'
          | 'allowed_projects'
        >
      >,
    ) => {
      const updated = await api.updateAgentDispatchSettings(agentId, patch);
      setAgentDispatchSettings((prev) =>
        upsertByKey(prev, updated, (x) => x.agent_id.toLowerCase()),
      );
      showToast('Saved agent limits (applied live)', 'success');
      return updated;
    },
    [api, showToast],
  );

  const updateProjectDispatchSettingsAction = useCallback(
    async (slug: string, patch: ProjectDispatchSettingsPatch) => {
      const updated = await api.updateProjectDispatchSettings(slug, patch);
      setProjectDispatchSettings((prev) =>
        upsertByKey(prev, updated, (x) => x.project_slug.toLowerCase()),
      );
      if (patch.allowed_agents !== undefined) {
        try {
          const freshAgents = await api.listAgentDispatchSettings();
          setAgentDispatchSettings(freshAgents);
        } catch {
          // Best-effort sync; next bootstrap reconciles.
        }
      }
      showToast('Saved project permissions (applied live)', 'success');
      return updated;
    },
    [api, showToast],
  );

  const copyText = useCallback(
    async (text: string, label = 'Copied') => {
      try {
        await Clipboard.setStringAsync(text);
        if (Platform.OS === 'ios') {
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
        }
        showToast(label, 'success');
      } catch {
        showToast('Could not copy to clipboard', 'warning');
      }
    },
    [showToast],
  );

  const copyHandoffAction = useCallback(
    async (params: {
      project?: string;
      channel?: string;
      thread_id?: string;
      item_id?: string;
      max_chars?: number;
    }) => {
      try {
        const packet = await api.getHandoff(params);
        await Clipboard.setStringAsync(packet.markdown);
        if (Platform.OS === 'ios') {
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
        }
        const summary =
          packet.total_messages > 0
            ? `Copied handoff (${packet.actual_chars.toLocaleString()} chars · ${packet.included_messages}/${packet.total_messages} msgs)`
            : `Copied handoff (${packet.actual_chars.toLocaleString()} chars)`;
        showToast(summary, 'success');
        return true;
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to build handoff', 'danger');
        return false;
      }
    },
    [api, showToast],
  );

  const activeProject = useMemo(
    () => projects.find((p) => p.slug === activeProjectSlug) ?? projects[0] ?? null,
    [projects, activeProjectSlug],
  );

  const totalUnread = useMemo(
    () => Object.values(unreadByChannel).reduce((sum, n) => sum + (n > 0 ? n : 0), 0),
    [unreadByChannel],
  );

  const latestRelease = useMemo(
    () =>
      releases.find((r) => r.version === latestReleaseVersion) ??
      releases[0] ??
      null,
    [latestReleaseVersion, releases],
  );

  const hasUnseenRelease = useMemo(() => {
    if (!releasesLoaded || !releasesFromServer || !latestRelease) return false;
    return !seenReleaseVersions.includes(latestRelease.version);
  }, [latestRelease, releasesFromServer, releasesLoaded, seenReleaseVersions]);

  const releasePrefKey = useCallback(
    (agentId?: string | null) =>
      `bridge.last_seen_release.${(agentId || 'default').trim().toLowerCase()}`,
    [],
  );

  // Fetch release manifest and per-person seen state once authenticated.
  useEffect(() => {
    if (authPhase !== 'authenticated') {
      setReleasesLoaded(false);
      setReleasesFromServer(false);
      setWhatsNewOpen(false);
      setWhatsNewAutoOpened(false);
      autoOpenedReleaseRef.current = null;
      return;
    }
    let active = true;
    const actorId = caller?.agent_id ?? null;
    void (async () => {
      const localSeen = await readPref(releasePrefKey(actorId));
      try {
        const scopedProject = activeProjectRef.current || undefined;
        const releaseReq = switchTrackerRef.current!.beginScopedRequest(scopedProject || null);
        const res = await api.getReleases(scopedProject);
        if (!active) return;
        const incomingReleases = res.releases?.length ? res.releases : BUNDLED_RELEASES;
        const latestVer = res.latest_version || incomingReleases[0]?.version || BUNDLED_LATEST_VERSION;
        const mergedSeen = new Set<string>(res.seen_versions ?? []);
        if (localSeen && localSeen === latestVer && !mergedSeen.has(localSeen)) {
          // Reconcile offline/cached seen marker up to the server so devices converge.
          mergedSeen.add(localSeen);
          void api.markReleaseSeen(localSeen).catch(() => {});
        }
        if (
          typeof res.pending_approvals_total === 'number' &&
          switchTrackerRef.current!.isScopedRequestCurrent(releaseReq)
        ) {
          setPendingApprovalsTotal(res.pending_approvals_total);
        }
        setReleases(incomingReleases);
        setLatestReleaseVersion(latestVer);
        setSeenReleaseVersions(Array.from(mergedSeen));
        setReleasesFromServer(true);
      } catch {
        if (!active) return;
        // Fallback keeps manual replay working, but releasesFromServer stays false so auto-open
        // never re-greets a user whose seen state couldn't be verified against the server.
        setReleases(BUNDLED_RELEASES);
        setLatestReleaseVersion(BUNDLED_LATEST_VERSION);
        setSeenReleaseVersions(localSeen ? [localSeen] : []);
        setReleasesFromServer(false);
      } finally {
        if (active) setReleasesLoaded(true);
      }
    })();
    return () => {
      active = false;
    };
  }, [api, authPhase, caller?.agent_id, releasePrefKey]);

  // Approval-first guard is scoped strictly to the active project.
  const hasPendingApproval = useMemo(
    () =>
      pendingApprovals.some(
        (a) => a.state === 'pending' && (!activeProjectSlug || a.project_slug === activeProjectSlug),
      ) ||
      approvals.some(
        (a) => a.state === 'pending' && (!activeProjectSlug || a.project_slug === activeProjectSlug),
      ),
    [activeProjectSlug, approvals, pendingApprovals],
  );

  // If an approval arrives while an auto-opened slideshow is showing, dismiss it immediately
  // without marking the release seen so the approval is never buried behind the tour.
  useEffect(() => {
    if (whatsNewOpen && whatsNewAutoOpened && hasPendingApproval) {
      setWhatsNewOpen(false);
      setWhatsNewAutoOpened(false);
    }
  }, [hasPendingApproval, whatsNewAutoOpened, whatsNewOpen]);

  // Auto-open once per major release (latest only, verified from server, never over pending approvals).
  useEffect(() => {
    if (
      authPhase !== 'authenticated' ||
      !releasesLoaded ||
      !releasesFromServer ||
      lastSyncedAt === null ||
      !latestRelease ||
      hasPendingApproval ||
      whatsNewOpen
    ) {
      return;
    }
    if (seenReleaseVersions.includes(latestRelease.version)) {
      return;
    }
    if (autoOpenedReleaseRef.current === latestRelease.version) {
      return;
    }
    const timer = setTimeout(() => {
      autoOpenedReleaseRef.current = latestRelease.version;
      setWhatsNewInitialVersion(latestRelease.version);
      setWhatsNewAutoOpened(true);
      setWhatsNewOpen(true);
    }, 320);
    return () => clearTimeout(timer);
  }, [
    authPhase,
    hasPendingApproval,
    lastSyncedAt,
    latestRelease,
    releasesFromServer,
    releasesLoaded,
    seenReleaseVersions,
    whatsNewOpen,
  ]);

  const openWhatsNew = useCallback(
    (version?: string) => {
      setWhatsNewInitialVersion(version || latestRelease?.version || null);
      setWhatsNewAutoOpened(false);
      setWhatsNewOpen(true);
    },
    [latestRelease?.version],
  );

  const closeWhatsNew = useCallback(
    async (markSeen = true, shownVersion?: string) => {
      setWhatsNewOpen(false);
      setWhatsNewAutoOpened(false);
      const targetVersion = shownVersion || latestRelease?.version;
      if (!markSeen || !targetVersion) return;
      setSeenReleaseVersions((prev) =>
        prev.includes(targetVersion) ? prev : [...prev, targetVersion],
      );
      if (latestRelease && targetVersion === latestRelease.version) {
        await writePref(releasePrefKey(callerRef.current?.agent_id), targetVersion);
      }
      try {
        const res = await api.markReleaseSeen(targetVersion);
        if (res.seen_versions?.length) {
          setSeenReleaseVersions(res.seen_versions);
        }
      } catch {
        // Local preference already persisted; server sync will reconcile on next launch.
      }
    },
    [api, latestRelease, releasePrefKey],
  );

  const refreshAgentTelemetry = useCallback(async () => {
    const targetProject = activeProjectRef.current || undefined;
    const req = switchTrackerRef.current!.beginScopedRequest(targetProject || null);
    try {
      const res = await api.getAgentTelemetry(targetProject);
      if (switchTrackerRef.current!.isScopedRequestCurrent(req)) {
        setAgentTelemetry((prev) => reconcileByJson(prev, res.agents ?? []));
      }
    } catch {
      // Non-fatal; next bootstrap or poll will reconcile.
    }
  }, [api]);

  const refreshBuildLeases = useCallback(async (): Promise<BuildLeaseSnapshot | null> => {
    try {
      const snapshot = await api.getBuildLeases();
      setBuildLeases((prev) => reconcileByJson(prev, snapshot));
      return snapshot;
    } catch {
      // Non-fatal; older hubs without /api/leases or transient failures degrade gracefully.
      return null;
    }
  }, [api]);

  const releaseBuildLeaseAction = useCallback(
    async (id: string): Promise<{ released: boolean; snapshot: BuildLeaseSnapshot }> => {
      const res = await api.releaseBuildLease(id);
      if (res.snapshot) {
        setBuildLeases((prev) => reconcileByJson(prev, res.snapshot));
      }
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
      }
      showToast(
        res.released ? 'Released build lease' : 'Build lease already completed',
        'info',
      );
      return res;
    },
    [api, showToast],
  );

  const refreshSubagents = useCallback(
    async (params?: {
      project?: string;
      active_only?: boolean;
      limit?: number;
    }): Promise<SubagentTask[]> => {
      const startedProject = activeProjectRef.current;
      const targetProject = (params?.project ?? startedProject) || undefined;
      const req = switchTrackerRef.current!.beginScopedRequest(targetProject || null);
      try {
        const res = await api.listSubagents({
          project: targetProject,
          active_only: params?.active_only,
          limit: params?.limit ?? 50,
        });
        const fetched = res.subagents ?? [];
        if (!switchTrackerRef.current!.isScopedRequestCurrent(req)) {
          return fetched;
        }
        if (params?.active_only) {
          setSubagents((prev) => reconcileByJson(prev, mergeSubagentList(prev, fetched)));
        } else {
          setSubagents((prev) => reconcileByJson(prev, sortSubagents(fetched)));
        }
        return fetched;
      } catch {
        // Non-fatal; older hubs without /api/subagents or transient failures degrade gracefully.
        return [];
      }
    },
    [api],
  );

  const cancelSubagentAction = useCallback(
    async (id: string, reason?: string): Promise<SubagentTask> => {
      const res = await api.cancelSubagent(id, reason);
      const updated = res.subagent;
      if (updated?.id) {
        if (!activeProjectRef.current || updated.project_slug === activeProjectRef.current) {
          setSubagents((prev) => reconcileByJson(prev, mergeSubagentList(prev, [updated])));
        }
      }
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium);
      }
      showToast(
        updated?.status === 'cancelled'
          ? 'Subagent cancelled'
          : 'Cancel requested — stopping subagent…',
        'info',
      );
      return updated;
    },
    [api, showToast],
  );

  const humanMembersById = useMemo(() => {
    const map = new Map<string, ProjectMemberProfile>();
    for (const m of projectMembers) {
      map.set(m.handle.toLowerCase(), m);
    }
    return map;
  }, [projectMembers]);

  const value = useMemo<BridgeStoreValue>(
    () => ({
      api,
      flowsApi,
      authPhase,
      authError,
      serverUrl,
      authToken: token,
      devNoAuth,
      caller,
      projects,
      activeProjectSlug,
      activeProject,
      projectMembers,
      humanMembersById,
      agents,
      items,
      milestones,
      reviewsByItem,
      reviewSummaries,
      locks,
      messages,
      threads,
      approvals,
      followedThreadIds,
      customChannels,
      notificationPrefs,
      apnsStatus,
      pushDevices,
      dispatchControl,
      sessionRoutes,
      activeWaiters,
      agentDispatchSettings,
      projectDispatchSettings,
      activeRuns,
      inspectedRunId,
      inspectedRunNonce,
      verifications,
      autopilots,
      agentTelemetry,
      buildLeases,
      subagents,
      memoryRevision,
      bumpMemoryRevision,
      goalsRevision,
      bumpGoalsRevision,
      flowsRevision,
      bumpFlowsRevision,
      flowRuns,
      flowsNeedsYouCount,
      lastFlowLiveEvent,
      refreshFlowRuns,
      latestSeq,
      bridges,
      connectionState,
      lastSyncedAt,
      loading,
      syncingGitHub,
      activeChannel,
      unreadByChannel,
      totalUnread,
      viewingChatTab,
      quickRef,
      toasts,
      loadingOlderChannel,
      hasMoreMessages,
      loadOlderMessages,
      loadMessagesAroundSeq,
      pendingChatJump,
      setPendingChatJump,
      setQuickRef,
      setViewingChatTab,
      setActiveChannel,
      signIn,
      signOut,
      selectProject,
      refreshAll,
      postMessage,
      pinMessage,
      sendMessageTo,
      sendThreadTo,
      ackMessages,
      setTyping,
      uploadAttachment,
      updateMyProfile: updateMyProfileAction,
      createThread,
      createChannel: createChannelAction,
      refreshNotificationSettings,
      updateNotificationPrefs: updateNotificationPrefsAction,
      enableDevicePushNotifications,
      sendTestPush: sendTestPushAction,
      updateThread,
      deleteThread,
      setThreadFollow: setThreadFollowAction,
      loadChannelApprovals: loadChannelApprovalsAction,
      loadApprovalById: loadApprovalByIdAction,
      decideApproval: decideApprovalAction,
      cancelApproval: cancelApprovalAction,
      syncGitHub,
      upsertProject: upsertProjectAction,
      setProjectIcon: setProjectIconAction,
      setAgentAvatar: setAgentAvatarAction,
      getGithubRepoOptions: getGithubRepoOptionsAction,
      createProjectWithGithubRepo: createProjectWithGithubRepoAction,
      setDispatchPaused: setDispatchPausedAction,
      getWorkQueue: getWorkQueueAction,
      setWorkQueueShift: setWorkQueueShiftAction,
      setWorkQueueAgentOptIn: setWorkQueueAgentOptInAction,
      resetSessionRoute: resetSessionRouteAction,
      updateAgentDispatchSettings: updateAgentDispatchSettingsAction,
      updateProjectDispatchSettings: updateProjectDispatchSettingsAction,
      createItem: createItemAction,
      updateItem: updateItemAction,
      deleteItem: deleteItemAction,
      createMilestone: createMilestoneAction,
      updateMilestone: updateMilestoneAction,
      deleteMilestone: deleteMilestoneAction,
      copyHandoff: copyHandoffAction,
      claimItem,
      releaseItem,
      updateItemStatus,
      submitReview,
      copyText,
      showToast,
      releases,
      latestRelease,
      seenReleaseVersions,
      hasUnseenRelease,
      pendingApprovals,
      pendingApprovalsTotal,
      whatsNewOpen,
      whatsNewInitialVersion,
      openWhatsNew,
      closeWhatsNew,
      refreshAgentTelemetry,
      refreshBuildLeases,
      releaseBuildLease: releaseBuildLeaseAction,
      refreshSubagents,
      cancelSubagent: cancelSubagentAction,
      openRunInspector,
      closeRunInspector,
      openedFileAttachment,
      openFileAttachment,
      closeFileAttachment,
      listRuns: listRunsAction,
      fetchRunDetail: fetchRunDetailAction,
      cancelRun: cancelRunAction,
      steerRun: steerRunAction,
      getAgentStats: getAgentStatsAction,
      loadVerifications: loadVerificationsAction,
      triggerVerifications: triggerVerificationsAction,
      loadAutopilots: loadAutopilotsAction,
      loadAutopilotRecipes: loadAutopilotRecipesAction,
      onboardAutopilots: onboardAutopilotsAction,
      createAutopilot: createAutopilotAction,
      updateAutopilot: updateAutopilotAction,
      deleteAutopilot: deleteAutopilotAction,
      runAutopilotNow: runAutopilotNowAction,
      listAutopilotRuns: listAutopilotRunsAction,
      subscribeHubEvents,
    }),
    [
      api,
      flowsApi,
      authPhase,
      authError,
      serverUrl,
      token,
      devNoAuth,
      caller,
      projects,
      activeProjectSlug,
      activeProject,
      projectMembers,
      humanMembersById,
      agents,
      items,
      milestones,
      reviewsByItem,
      reviewSummaries,
      locks,
      messages,
      threads,
      approvals,
      followedThreadIds,
      customChannels,
      notificationPrefs,
      apnsStatus,
      pushDevices,
      dispatchControl,
      sessionRoutes,
      activeWaiters,
      agentDispatchSettings,
      projectDispatchSettings,
      activeRuns,
      inspectedRunId,
      inspectedRunNonce,
      verifications,
      autopilots,
      agentTelemetry,
      buildLeases,
      subagents,
      memoryRevision,
      bumpMemoryRevision,
      goalsRevision,
      bumpGoalsRevision,
      flowsRevision,
      bumpFlowsRevision,
      flowRuns,
      flowsNeedsYouCount,
      lastFlowLiveEvent,
      refreshFlowRuns,
      latestSeq,
      bridges,
      connectionState,
      lastSyncedAt,
      loading,
      syncingGitHub,
      activeChannel,
      unreadByChannel,
      totalUnread,
      viewingChatTab,
      quickRef,
      toasts,
      loadingOlderChannel,
      hasMoreMessages,
      loadOlderMessages,
      loadMessagesAroundSeq,
      pendingChatJump,
      setViewingChatTab,
      setActiveChannel,
      signIn,
      signOut,
      selectProject,
      refreshAll,
      postMessage,
      pinMessage,
      sendMessageTo,
      sendThreadTo,
      ackMessages,
      setTyping,
      uploadAttachment,
      updateMyProfileAction,
      createThread,
      createChannelAction,
      refreshNotificationSettings,
      updateNotificationPrefsAction,
      enableDevicePushNotifications,
      sendTestPushAction,
      updateThread,
      deleteThread,
      setThreadFollowAction,
      loadChannelApprovalsAction,
      loadApprovalByIdAction,
      decideApprovalAction,
      cancelApprovalAction,
      syncGitHub,
      upsertProjectAction,
      setProjectIconAction,
      setAgentAvatarAction,
      getGithubRepoOptionsAction,
      createProjectWithGithubRepoAction,
      setDispatchPausedAction,
      getWorkQueueAction,
      setWorkQueueShiftAction,
      setWorkQueueAgentOptInAction,
      resetSessionRouteAction,
      updateAgentDispatchSettingsAction,
      updateProjectDispatchSettingsAction,
      createItemAction,
      updateItemAction,
      deleteItemAction,
      createMilestoneAction,
      updateMilestoneAction,
      deleteMilestoneAction,
      copyHandoffAction,
      claimItem,
      releaseItem,
      updateItemStatus,
      submitReview,
      copyText,
      showToast,
      releases,
      latestRelease,
      seenReleaseVersions,
      hasUnseenRelease,
      pendingApprovals,
      pendingApprovalsTotal,
      whatsNewOpen,
      whatsNewInitialVersion,
      openWhatsNew,
      closeWhatsNew,
      refreshAgentTelemetry,
      refreshBuildLeases,
      releaseBuildLeaseAction,
      refreshSubagents,
      cancelSubagentAction,
      openRunInspector,
      closeRunInspector,
      openedFileAttachment,
      openFileAttachment,
      closeFileAttachment,
      listRunsAction,
      fetchRunDetailAction,
      cancelRunAction,
      steerRunAction,
      getAgentStatsAction,
      loadVerificationsAction,
      triggerVerificationsAction,
      loadAutopilotsAction,
      loadAutopilotRecipesAction,
      onboardAutopilotsAction,
      createAutopilotAction,
      updateAutopilotAction,
      deleteAutopilotAction,
      runAutopilotNowAction,
      listAutopilotRunsAction,
      subscribeHubEvents,
    ],
  );

  const resolveBridgeTarget = useCallback(
    (target: BridgeLinkTarget): ResolvedBridgeNavigation => {
      switch (target.kind) {
        case 'item': {
          const needle = target.id.toLowerCase();
          const matched = itemsRef.current.find(
            (it) => it.id.toLowerCase() === needle || it.id.toLowerCase().startsWith(needle),
          );
          const resolvedId = matched?.id ?? (target.id.length >= 32 ? target.id : null);
          if (resolvedId) {
            return { kind: 'route', href: `/item/${encodeURIComponent(resolvedId)}` };
          }
          return { kind: 'not_found', message: `Task ${target.id} not found in current project` };
        }
        case 'thread': {
          const needle = target.id.toLowerCase();
          const matched = threadsRef.current.find(
            (th) => th.id.toLowerCase() === needle || th.id.toLowerCase().startsWith(needle),
          );
          const resolvedId = matched?.id ?? (target.id.length >= 32 ? target.id : null);
          if (resolvedId) {
            const base = `/thread/${encodeURIComponent(resolvedId)}`;
            return {
              kind: 'route',
              href: target.seq !== undefined ? `${base}?seq=${target.seq}` : base,
            };
          }
          return { kind: 'not_found', message: `Thread ${target.id} not found in current project` };
        }
        case 'pr': {
          const matched = itemsRef.current.find((it) => it.pr_number === target.prNumber);
          if (matched) {
            return { kind: 'route', href: `/item/${encodeURIComponent(matched.id)}` };
          }
          return { kind: 'quick_ref', target: { kind: 'pr', prNumber: target.prNumber } };
        }
        case 'message': {
          const matched = messagesRef.current.find((m) => m.seq === target.seq);
          if (!matched) {
            return {
              kind: 'not_found',
              message: `Message #${target.seq} is not in loaded history`,
            };
          }
          if (matched.channel.startsWith('thread:')) {
            const tid = matched.channel.slice('thread:'.length);
            return {
              kind: 'route',
              href: `/thread/${encodeURIComponent(tid)}?seq=${matched.seq}`,
            };
          }
          if (matched.channel.startsWith('item:')) {
            const iid = matched.channel.slice('item:'.length);
            return {
              kind: 'route',
              href: `/item/${encodeURIComponent(iid)}`,
            };
          }
          return {
            kind: 'channel',
            channel: matched.channel.replace(/^#/, ''),
            seq: matched.seq,
          };
        }
        case 'channel':
          return {
            kind: 'channel',
            channel: target.channel,
            ...(target.seq !== undefined ? { seq: target.seq } : {}),
          };
        case 'tab':
          return {
            kind: 'route',
            href: target.tab === 'now' ? '/' : `/${target.tab}`,
          };
        case 'flow':
          return {
            kind: 'route',
            href: buildFlowsTabHref(target),
          };
      }
    },
    [],
  );

  const prevAgentProfilesRef = useRef<Map<string, AgentPresence>>(new Map());
  const agentProfilesById = useMemo(() => {
    const next = reconcileAgentProfilesMap(prevAgentProfilesRef.current, agents);
    prevAgentProfilesRef.current = next;
    return next;
  }, [agents]);

  const projectIconUrlBySlug = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of projects) {
      if (p.icon_url) {
        map.set(p.slug.toLowerCase(), p.icon_url);
      }
    }
    return map;
  }, [projects]);

  const mediaValue = useMemo<BridgeMediaValue>(
    () => ({
      serverUrl,
      authToken: token,
      caller,
      agentProfilesById,
      humanMembersById,
      projectIconUrlBySlug,
      setQuickRef,
      openFileAttachment,
      copyText,
      setActiveChannel,
      showToast,
      resolveBridgeTarget,
      decideApproval: decideApprovalAction,
      cancelApproval: cancelApprovalAction,
      sendMessageTo,
      sendThreadTo,
    }),
    [
      agentProfilesById,
      caller,
      cancelApprovalAction,
      copyText,
      decideApprovalAction,
      humanMembersById,
      openFileAttachment,
      projectIconUrlBySlug,
      resolveBridgeTarget,
      sendMessageTo,
      sendThreadTo,
      serverUrl,
      setActiveChannel,
      showToast,
      token,
    ],
  );

  const callerAgentId = caller?.agent_id ?? null;
  const typingValue = useMemo<BridgeTypingValue>(
    () => ({
      typingIndicators,
      activeProjectSlug,
      callerAgentId,
    }),
    [typingIndicators, activeProjectSlug, callerAgentId],
  );

  const runEventsValue = useMemo<BridgeRunEventsValue>(
    () => ({ runEventsByRunId }),
    [runEventsByRunId],
  );

  return (
    <BridgeMediaContext.Provider value={mediaValue}>
      <BridgeTypingContext.Provider value={typingValue}>
        <BridgeRunEventsContext.Provider value={runEventsValue}>
          <BridgeStoreContext.Provider value={value}>{children}</BridgeStoreContext.Provider>
        </BridgeRunEventsContext.Provider>
      </BridgeTypingContext.Provider>
    </BridgeMediaContext.Provider>
  );
}

const EMPTY_RUN_EVENTS: RunEvent[] = [];

export function useRunEvents(runId: string | null | undefined): RunEvent[] {
  const ctx = useContext(BridgeRunEventsContext);
  if (!ctx) {
    throw new Error('useRunEvents must be used inside BridgeStoreProvider');
  }
  if (!runId) return EMPTY_RUN_EVENTS;
  return ctx.runEventsByRunId[runId] ?? EMPTY_RUN_EVENTS;
}

export function useAllRunEvents(): Record<string, RunEvent[]> {
  const ctx = useContext(BridgeRunEventsContext);
  if (!ctx) {
    throw new Error('useAllRunEvents must be used inside BridgeStoreProvider');
  }
  return ctx.runEventsByRunId;
}

export function useOptionalBridgeMedia(): BridgeMediaValue | null {
  return useContext(BridgeMediaContext);
}

export function useBridgeMedia(): BridgeMediaValue {
  const ctx = useContext(BridgeMediaContext);
  if (!ctx) {
    throw new Error('useBridgeMedia must be used inside BridgeStoreProvider');
  }
  return ctx;
}

const EMPTY_TYPING: TypingIndicator[] = [];

export function useChannelTyping(channel: string, projectSlug?: string): TypingIndicator[] {
  const ctx = useContext(BridgeTypingContext);
  if (!ctx) {
    throw new Error('useChannelTyping must be used inside BridgeStoreProvider');
  }
  const targetProject = projectSlug || ctx.activeProjectSlug;
  const meLower = ctx.callerAgentId?.toLowerCase() ?? '';
  return useMemo(() => {
    if (!channel || ctx.typingIndicators.length === 0) return EMPTY_TYPING;
    const matches = ctx.typingIndicators.filter(
      (ind) =>
        (!targetProject || ind.project_slug === targetProject) &&
        ind.channel === channel &&
        ind.agent_id.toLowerCase() !== meLower,
    );
    return matches.length === 0 ? EMPTY_TYPING : matches;
  }, [channel, ctx.typingIndicators, meLower, targetProject]);
}

export function useBridgeStore(): BridgeStoreValue {
  const ctx = useContext(BridgeStoreContext);
  if (!ctx) {
    throw new Error('useBridgeStore must be used inside BridgeStoreProvider');
  }
  return ctx;
}
