import { Platform } from 'react-native';

import type {
  AcceptanceCriterion,
  AgentDispatchSettings,
  AgentPresence,
  AgentRunStats,
  AgentTelemetryResponse,
  AgentVoices,
  ApprovalKind,
  ApprovalRequest,
  ApprovalState,
  AttachmentMeta,
  AutopilotRecipeCatalog,
  AutopilotRule,
  AutopilotRun,
  BootstrapResponse,
  BuildLeaseSnapshot,
  Call,
  CallLine,
  CallProposal,
  ChatSearchResponse,
  ConfigSnippetsResponse,
  CreateAutopilotRuleInput,
  CreateCallProposalInput,
  CreateExternalSkillRegistryInput,
  CreateGithubRepoProjectInput,
  CreateGithubRepoProjectResponse,
  CreateMilestoneInput,
  CreateProjectMemoryInput,
  CreateProjectSkillInput,
  CreatedAgentToken,
  CreatedInvite,
  CreatedToken,
  CreateTokenInput,
  DecideApprovalInput,
  DelegationGrant,
  EditCallProposalInput,
  InvitePreview,
  JoinCallResponse,
  MemberRole,
  MemberSummary,
  MyAccount,
  MyProjectWorkGrants,
  OnboardAutopilotsInput,
  OnboardAutopilotsResponse,
  ProjectInvite,
  ProjectMembership,
  RedeemedInvite,
  DispatchBootstrapSnapshot,
  DispatchConfigDocumentResponse,
  DispatchConfigValidation,
  DispatchControl,
  DispatchModelCatalogResponse,
  DispatchRun,
  DispatchRunState,
  FileKind,
  FindingState,
  ForumThread,
  GithubRepoOptionsResponse,
  Goal,
  GoalEvidence,
  GoalEvidenceSource,
  GoalExperiment,
  GoalLink,
  GoalLinkKind,
  GoalMeeting,
  GoalMeetingConfig,
  GoalStatus,
  GoalStepSubmission,
  HandoffPacket,
  CreateGoalInput,
  StartGoalMeetingInput,
  SubmitGoalStepInput,
  TriggerGoalPlanResponse,
  UpdateGoalInput,
  UpdateGoalAutonomyInput,
  UpsertGoalExperimentInput,
  UpsertGoalMeetingConfigInput,
  GoalCheckin,
  RunGoalCheckinResponse,
  RecordGoalEvidenceInput,
  ItemChecks,
  ItemDiffResponse,
  ItemKind,
  PrAction,
  PrMergeMethod,
  ItemStatus,
  MarkReleaseSeenResponse,
  MemoryExportResponse,
  MemoryImportInput,
  MemoryImportResponse,
  MemoryRecallLogEntry,
  MemoryRecallRequest,
  MemoryRecallResponse,
  MemoryReindexResponse,
  Message,
  MessageReadEvent,
  Milestone,
  NotificationPreferences,
  NotificationsSettingsResponse,
  Priority,
  Project,
  ProjectChannel,
  ProjectFilesResponse,
  ProjectDispatchSettings,
  ProjectDispatchSettingsPatch,
  ProjectHookDescriptor,
  ProjectHooksSettingsResponse,
  ProjectMemoriesResponse,
  ProjectMemory,
  ProjectMemorySettings,
  GlobalSkillsResponse,
  ExternalSkillRegistriesResponse,
  ExternalSkillRegistry,
  ProjectSkill,
  ProjectSkillEvalReport,
  ProjectSkillOverride,
  ProjectSkillOverrideInput,
  ProjectSkillsResponse,
  PromotePlaybookToSkillInput,
  PromotePlaybookToSkillResponse,
  RunProjectSkillEvalsInput,
  SkillReindexResponse,
  SkillTriggerTestInput,
  SkillTriggerTestResponse,
  SyncExternalSkillRegistryResponse,
  RedactedPushDevice,
  ReleasesResponse,
  ResolvePinnedBudgetOverflowInput,
  ResolvePinnedBudgetOverflowResponse,
  ReviewFinding,
  ReviewQueueEntry,
  ReviewRecord,
  ReviewVerdict,
  RunContextTraceResponse,
  RunDetailResponse,
  SaveDispatchConfigResponse,
  SearchScope,
  SendMessageToResponse,
  SessionResponse,
  SessionRoute,
  SessionState,
  SetAgentAvatarInput,
  SetProjectIconInput,
  StalledItem,
  SteerMode,
  SubagentTask,
  TestPushReport,
  ThreadWakeMode,
  UpdateProjectHookSettingInput,
  UpdateProjectMemoryInput,
  UpdateProjectMemorySettingsInput,
  UpdateProjectSkillInput,
  UpdateExternalSkillRegistryInput,
  TaskSyncStatus,
  ThreadDetailResponse,
  ThreadFollow,
  TokenRecord,
  TriggerVerificationsResponse,
  TypingIndicator,
  UpdateAutopilotRuleInput,
  UpdateMilestoneInput,
  UpdateMyProfileInput,
  UpsertProjectInput,
  UserProfile,
  VerificationRun,
  VoiceCheckReport,
  UpdateJob,
  UpdateStatus,
  VoiceSettings,
  VoiceSettingsPatch,
  VoiceSetupStatus,
  VoiceStatus,
  WorkItem,
  WorkQueueStatus,
} from '@/types/bridge';

export class ApiError extends Error {
  readonly status: number;
  readonly body: unknown;

  constructor(status: number, message: string, body: unknown = null) {
    super(message || `HTTP ${status}`);
    this.name = 'ApiError';
    this.status = status;
    this.body = body;
  }
}

export interface ApiClientConfig {
  getServerUrl: () => string;
  getToken: () => string;
  onUnauthorized?: () => void;
}

export interface DictationPolishRequest {
  raw_text: string;
  draft_prefix?: string;
  project_slug?: string;
  channel?: string;
  recent_messages?: Array<{ sender?: string; body: string }>;
  agents?: Array<{ agent_id: string; display_name?: string | null }>;
  candidates?: string[];
  alternatives?: string[];
}

export interface DictationPolishResponse {
  polished: string;
  changed: boolean;
  source: 'llm' | 'local' | 'passthrough';
  latency_ms: number;
}

function buildQuery(params?: Record<string, string | number | boolean | undefined | null>): string {
  if (!params) return '';
  const search = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== '') {
      search.set(k, String(v));
    }
  }
  const str = search.toString();
  return str ? `?${str}` : '';
}

export function createBridgeApi(config: ApiClientConfig) {
  async function request<T>(
    method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE',
    path: string,
    body?: unknown,
    opts?: {
      skipAuthCallback?: boolean;
      serverUrlOverride?: string;
      tokenOverride?: string;
      timeoutMs?: number;
      signal?: AbortSignal;
      /** Give back a successful response's bytes rather than parsing them. */
      binary?: boolean;
    },
  ): Promise<T> {
    const base = (opts?.serverUrlOverride ?? config.getServerUrl()).trim().replace(/\/+$/, '');
    const url = `${base}${path}`;
    const headers: Record<string, string> = {
      Accept: 'application/json',
    };
    if (method === 'GET') {
      headers['Cache-Control'] = 'no-cache';
      headers.Pragma = 'no-cache';
    }

    const isWeb = Platform.OS === 'web';
    const token = (opts?.tokenOverride ?? config.getToken()).trim();
    if (!isWeb && token) {
      headers.Authorization = `Bearer ${token}`;
    } else if (isWeb && opts?.tokenOverride) {
      headers.Authorization = `Bearer ${opts.tokenOverride.trim()}`;
    }

    const timeoutMs = opts?.timeoutMs ?? 15_000;
    const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
    const externalSignal = opts?.signal;
    const onExternalAbort = () => {
      controller?.abort();
    };
    if (externalSignal) {
      if (externalSignal.aborted) {
        controller?.abort();
      } else {
        externalSignal.addEventListener('abort', onExternalAbort, { once: true });
      }
    }
    const timeoutId =
      controller && timeoutMs > 0
        ? setTimeout(() => {
            controller.abort();
          }, timeoutMs)
        : null;

    const init: RequestInit = {
      method,
      headers,
      ...(isWeb ? { credentials: 'include' as const, cache: 'no-store' as const } : {}),
      ...(controller ? { signal: controller.signal } : {}),
    };

    if (body !== undefined) {
      headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(body);
    }

    let res: Response;
    try {
      res = await fetch(url, init);
    } finally {
      if (timeoutId !== null) clearTimeout(timeoutId);
      if (externalSignal) externalSignal.removeEventListener('abort', onExternalAbort);
    }
    if (res.status === 401) {
      if (!opts?.skipAuthCallback && config.onUnauthorized) {
        config.onUnauthorized();
      }
      throw new ApiError(401, 'Authentication required');
    }

    if (opts?.binary && res.ok) return (await res.arrayBuffer()) as T;

    const contentType = res.headers.get('content-type') ?? '';
    let parsed: unknown = null;
    if (res.status !== 204) {
      if (contentType.includes('application/json')) {
        parsed = await res.json().catch(() => null);
      } else {
        const text = await res.text().catch(() => '');
        try {
          parsed = text ? JSON.parse(text) : null;
        } catch {
          parsed = text;
        }
      }
    }

    if (!res.ok) {
      let msg = `Request failed (${res.status})`;
      if (parsed && typeof parsed === 'object') {
        const rec = parsed as Record<string, unknown>;
        if (typeof rec.error === 'string' && rec.error.trim()) {
          msg = rec.error;
        } else if (typeof rec.message === 'string' && rec.message.trim()) {
          msg = rec.message;
        }
      } else if (typeof parsed === 'string' && parsed.trim()) {
        msg = parsed;
      }
      throw new ApiError(res.status, msg, parsed);
    }

    return parsed as T;
  }

  return {
    health: (serverUrlOverride?: string) =>
      request<{ status: string; version: string }>('GET', '/health', undefined, {
        skipAuthCallback: true,
        serverUrlOverride,
      }),

    createSession: (token: string, serverUrlOverride?: string) =>
      request<SessionResponse>(
        'POST',
        '/api/auth/session',
        { token },
        { skipAuthCallback: true, serverUrlOverride },
      ),

    clearSession: () =>
      request<SessionResponse>('DELETE', '/api/auth/session', undefined, {
        skipAuthCallback: true,
      }),

    listTokens: () => request<TokenRecord[]>('GET', '/api/tokens'),

    createToken: (payload: CreateTokenInput) =>
      request<CreatedToken>('POST', '/api/tokens', payload),

    revokeToken: (id: string) =>
      request<TokenRecord>('DELETE', `/api/tokens/${encodeURIComponent(id)}`),

    previewInvite: (code: string, serverUrlOverride?: string) =>
      request<InvitePreview>(
        'POST',
        '/api/invites/preview',
        { code },
        { skipAuthCallback: true, serverUrlOverride },
      ),

    redeemInvite: (
      payload: { code: string; handle: string; display_name?: string },
      serverUrlOverride?: string,
    ) =>
      request<RedeemedInvite>('POST', '/api/invites/redeem', payload, {
        skipAuthCallback: true,
        serverUrlOverride,
      }),

    listInvites: (project: string) =>
      request<ProjectInvite[]>('GET', `/api/projects/${encodeURIComponent(project)}/invites`),

    createInvite: (project: string, role: MemberRole, expiresInSecs: number) =>
      request<CreatedInvite>('POST', `/api/projects/${encodeURIComponent(project)}/invites`, {
        role,
        expires_in_secs: expiresInSecs,
      }),

    revokeInvite: (id: string) =>
      request<ProjectInvite>('DELETE', `/api/invites/${encodeURIComponent(id)}`),

    /** Everyone on the hub, including revoked members. */
    listMembers: () => request<MemberSummary[]>('GET', '/api/members'),

    revokeMember: (memberId: string) =>
      request<unknown>('DELETE', `/api/members/${encodeURIComponent(memberId)}`),

    /** `null` removes the limit. */
    setDailyTurnLimit: (memberId: string, limit: number | null) =>
      request<unknown>(
        limit === null ? 'DELETE' : 'PUT',
        `/api/members/${encodeURIComponent(memberId)}/daily-turn-limit`,
        limit === null ? undefined : { limit },
      ),

    setMemberRole: (project: string, memberId: string, role: MemberRole) =>
      request<ProjectMembership>(
        'PUT',
        `/api/projects/${encodeURIComponent(project)}/members/${encodeURIComponent(memberId)}`,
        { role },
      ),

    removeMember: (project: string, memberId: string) =>
      request<unknown>(
        'DELETE',
        `/api/projects/${encodeURIComponent(project)}/members/${encodeURIComponent(memberId)}`,
      ),

    listWorkGrants: (project: string) =>
      request<DelegationGrant[]>('GET', `/api/projects/${encodeURIComponent(project)}/delegation`),

    setWorkGrant: (project: string, memberId: string, allowed: boolean) =>
      request<unknown>(
        allowed ? 'PUT' : 'DELETE',
        `/api/projects/${encodeURIComponent(project)}/delegation/${encodeURIComponent(memberId)}`,
      ),

    getMyAccount: () => request<MyAccount>('GET', '/api/me'),

    updateMyProfile: (payload: UpdateMyProfileInput) =>
      request<UserProfile>('PATCH', '/api/me/profile', payload),

    createMyAgentToken: (payload: { handle: string; model?: string }) =>
      request<CreatedAgentToken>('POST', '/api/me/agents', payload),

    revokeMyToken: (id: string) =>
      request<TokenRecord>('DELETE', `/api/me/agents/${encodeURIComponent(id)}`),

    /** Who a member can let hand work to their agents, per project. */
    listMyWorkGrants: () => request<MyProjectWorkGrants[]>('GET', '/api/me/work-grants'),

    setMyWorkGrant: (project: string, grantee: string, allowed: boolean) =>
      request<unknown>(
        allowed ? 'PUT' : 'DELETE',
        `/api/me/work-grants/${encodeURIComponent(project)}/${encodeURIComponent(grantee)}`,
      ),

    getBootstrap: (
      project?: string,
      opts?: { skipAuthCallback?: boolean; serverUrlOverride?: string; tokenOverride?: string },
    ) =>
      request<BootstrapResponse>(
        'GET',
        `/api/bootstrap${buildQuery({ project })}`,
        undefined,
        opts,
      ),

    getReviewQueue: (params?: { project?: string }) =>
      request<ReviewQueueEntry[]>('GET', `/api/review-queue${buildQuery(params)}`),

    listMessages: (params?: {
      project?: string;
      channel?: string;
      since_seq?: number;
      before_seq?: number;
      limit?: number;
    }) => request<Message[]>('GET', `/api/messages${buildQuery(params)}`),

    postMessage: (payload: {
      project_slug: string;
      channel: string;
      body: string;
      author_id?: string;
      author_display?: string;
      mentions?: string[];
      mirror_to_discord?: boolean;
    }) => request<Message>('POST', '/api/messages', payload),

    pinMessage: (seq: number, pinned: boolean) =>
      request<Message>('PATCH', `/api/messages/${encodeURIComponent(String(seq))}/pin`, { pinned }),

    sendMessageTo: (seq: number, targets: string[]) =>
      request<SendMessageToResponse>(
        'POST',
        `/api/messages/${encodeURIComponent(String(seq))}/send-to`,
        { targets },
      ),

    ackMessages: (seqs: number[]) =>
      request<{ reader_id: string; acked: number; messages: Message[] }>(
        'POST',
        '/api/messages/ack',
        { seqs },
      ),

    listMessageReads: (params?: { project?: string; since?: string; limit?: number }) =>
      request<MessageReadEvent[]>('GET', `/api/messages/reads${buildQuery(params)}`),

    listTyping: (params?: { project?: string; channel?: string }) =>
      request<TypingIndicator[]>('GET', `/api/typing${buildQuery(params)}`),

    setTyping: (payload: {
      project_slug: string;
      channel: string;
      typing?: boolean;
      status?: string;
      ttl_secs?: number;
    }) =>
      request<{ typing: boolean; indicator: TypingIndicator | null }>('POST', '/api/typing', payload),

    uploadAttachment: (payload: {
      project_slug?: string;
      filename: string;
      content_type?: string;
      data_base64: string;
    }) => request<AttachmentMeta>('POST', '/api/attachments', payload, { timeoutMs: 180_000 }),

    setAttachmentArchived: (id: string, archived: boolean) =>
      request<AttachmentMeta>('PATCH', `/api/attachments/${encodeURIComponent(id)}`, { archived }),

    deleteAttachment: (id: string) =>
      request<void>('DELETE', `/api/attachments/${encodeURIComponent(id)}`),

    listProjectFiles: (
      projectSlug: string,
      params?: {
        channel?: string;
        q?: string;
        kind?: FileKind;
        archived?: boolean;
        limit?: number;
        offset?: number;
        signal?: AbortSignal;
      },
    ) =>
      request<ProjectFilesResponse>(
        'GET',
        `/api/projects/${encodeURIComponent(projectSlug)}/files${buildQuery({
          channel: params?.channel,
          q: params?.q,
          kind: params?.kind,
          archived: params?.archived ? 'true' : undefined,
          limit: params?.limit,
          offset: params?.offset,
        })}`,
        undefined,
        { signal: params?.signal },
      ),

    listThreads: (params?: { project?: string; category?: string }) =>
      request<ForumThread[]>('GET', `/api/threads${buildQuery(params)}`),

    getThread: (id: string) =>
      request<ThreadDetailResponse>('GET', `/api/threads/${encodeURIComponent(id)}`),

    createThread: (payload: {
      project_slug: string;
      title: string;
      body: string;
      category?: string;
      tags?: string[];
      pinned?: boolean;
    }) => request<ForumThread>('POST', '/api/threads', payload),

    updateThread: (
      id: string,
      patch: {
        title?: string;
        body?: string;
        category?: string;
        pinned?: boolean;
        locked?: boolean;
        archived?: boolean;
        wake_mode?: ThreadWakeMode;
      },
    ) => request<ForumThread>('PATCH', `/api/threads/${encodeURIComponent(id)}`, patch),

    deleteThread: (id: string) =>
      request<void>('DELETE', `/api/threads/${encodeURIComponent(id)}`),

    setThreadFollow: (id: string, following: boolean) =>
      request<ThreadFollow>('POST', `/api/threads/${encodeURIComponent(id)}/follow`, { following }),

    sendThreadTo: (id: string, targets: string[]) =>
      request<SendMessageToResponse>('POST', `/api/threads/${encodeURIComponent(id)}/send-to`, {
        targets,
      }),

    listApprovals: (params?: {
      project?: string;
      project_slug?: string;
      channel?: string;
      state?: ApprovalState;
      kind?: ApprovalKind;
      limit?: number;
      signal?: AbortSignal;
    }) =>
      request<ApprovalRequest[]>(
        'GET',
        `/api/approvals${buildQuery({
          project: params?.project ?? params?.project_slug,
          channel: params?.channel,
          state: params?.state,
          kind: params?.kind,
          limit: params?.limit,
        })}`,
        undefined,
        { signal: params?.signal },
      ),

    getApproval: (id: string) =>
      request<ApprovalRequest>('GET', `/api/approvals/${encodeURIComponent(id)}`),

    decideApproval: (
      id: string,
      decisionOrInput: string | DecideApprovalInput,
      note?: string,
    ) => {
      const payload: DecideApprovalInput =
        typeof decisionOrInput === 'string'
          ? { decision: decisionOrInput, note }
          : decisionOrInput;
      return request<{
        approval: ApprovalRequest;
        audit_message_seq: number;
        applied_project_settings?: boolean;
      }>(
        'POST',
        `/api/approvals/${encodeURIComponent(id)}/decide`,
        payload,
      );
    },

    cancelApproval: (id: string) =>
      request<ApprovalRequest>('POST', `/api/approvals/${encodeURIComponent(id)}/cancel`, {}),

    createItem: (payload: {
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
    }) => request<WorkItem>('POST', '/api/items', payload),

    getItem: (id: string) =>
      request<WorkItem>('GET', `/api/items/${encodeURIComponent(id)}`),

    getItemDiff: (id: string) =>
      request<ItemDiffResponse>('GET', `/api/items/${encodeURIComponent(id)}/diff`),

    getItemChecks: (id: string) =>
      request<ItemChecks>('GET', `/api/items/${encodeURIComponent(id)}/checks`),

    prAction: (
      id: string,
      body: { action: PrAction; head_sha?: string; merge_method?: PrMergeMethod },
    ) =>
      request<{ changed: boolean }>('POST', `/api/items/${encodeURIComponent(id)}/pr-actions`, body),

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
    ) => request<WorkItem>('PATCH', `/api/items/${encodeURIComponent(id)}`, patch),

    deleteItem: (id: string) =>
      request<void>('DELETE', `/api/items/${encodeURIComponent(id)}`),

    listMilestones: (projectSlug: string) =>
      request<Milestone[]>(
        'GET',
        `/api/projects/${encodeURIComponent(projectSlug)}/milestones`,
      ),

    getMilestone: (id: string) =>
      request<Milestone>('GET', `/api/milestones/${encodeURIComponent(id)}`),

    createMilestone: (projectSlug: string, payload: CreateMilestoneInput) =>
      request<Milestone>(
        'POST',
        `/api/projects/${encodeURIComponent(projectSlug)}/milestones`,
        payload,
      ),

    updateMilestone: (id: string, patch: UpdateMilestoneInput) =>
      request<Milestone>('PATCH', `/api/milestones/${encodeURIComponent(id)}`, patch),

    deleteMilestone: (id: string) =>
      request<{ deleted: boolean; milestone_id: string; unscheduled_items: number }>(
        'DELETE',
        `/api/milestones/${encodeURIComponent(id)}`,
      ),

    listStalledItems: (projectSlug?: string, milestoneId?: string) =>
      request<StalledItem[]>(
        'GET',
        `/api/stalled${buildQuery({ project: projectSlug, milestone_id: milestoneId })}`,
      ),

    listGoals: (projectSlug: string, status?: GoalStatus) =>
      request<Goal[]>(
        'GET',
        `/api/projects/${encodeURIComponent(projectSlug)}/goals${buildQuery({ status })}`,
      ),

    getGoal: (id: string) => request<Goal>('GET', `/api/goals/${encodeURIComponent(id)}`),

    createGoal: (projectSlug: string, payload: CreateGoalInput) =>
      request<Goal>('POST', `/api/projects/${encodeURIComponent(projectSlug)}/goals`, payload),

    updateGoal: (id: string, patch: UpdateGoalInput) =>
      request<Goal>('PATCH', `/api/goals/${encodeURIComponent(id)}`, patch),

    setGoalAutonomy: (id: string, patch: UpdateGoalAutonomyInput) =>
      request<Goal>('PATCH', `/api/goals/${encodeURIComponent(id)}/autonomy`, patch),

    deleteGoal: (id: string) =>
      request<{ deleted: boolean; goal_id: string; project_slug: string }>(
        'DELETE',
        `/api/goals/${encodeURIComponent(id)}`,
      ),

    listGoalLinks: (id: string) =>
      request<GoalLink[]>('GET', `/api/goals/${encodeURIComponent(id)}/links`),

    addGoalLink: (
      id: string,
      payload: {
        target_kind: GoalLinkKind;
        target_id: string;
        checklist_item_id?: string | null;
      },
    ) => request<GoalLink>('POST', `/api/goals/${encodeURIComponent(id)}/links`, payload),

    removeGoalLink: (id: string, targetKind: GoalLinkKind, targetId: string) =>
      request<{ goal_id: string; target_kind: GoalLinkKind; target_id: string; removed: boolean }>(
        'DELETE',
        `/api/goals/${encodeURIComponent(id)}/links/${encodeURIComponent(targetKind)}/${encodeURIComponent(targetId)}`,
      ),

    listGoalEvidence: (id: string, params?: { source?: GoalEvidenceSource; limit?: number }) =>
      request<GoalEvidence[]>(
        'GET',
        `/api/goals/${encodeURIComponent(id)}/evidence${buildQuery({
          source: params?.source,
          limit: params?.limit,
        })}`,
      ),

    recordGoalEvidence: (id: string, payload: RecordGoalEvidenceInput) =>
      request<{ evidence: GoalEvidence; goal: Goal }>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/evidence`,
        payload,
      ),

    listGoalCheckins: (id: string, limit?: number) =>
      request<GoalCheckin[]>(
        'GET',
        `/api/goals/${encodeURIComponent(id)}/checkins${buildQuery({ limit })}`,
      ),

    runGoalCheckin: (id: string) =>
      request<RunGoalCheckinResponse>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/checkin`,
      ),

    listGoalMeetingConfigs: (id: string) =>
      request<GoalMeetingConfig[]>(
        'GET',
        `/api/goals/${encodeURIComponent(id)}/meeting-configs`,
      ),

    createGoalMeetingConfig: (id: string, payload: UpsertGoalMeetingConfigInput) =>
      request<GoalMeetingConfig>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/meeting-configs`,
        payload,
      ),

    updateGoalMeetingConfig: (
      id: string,
      configId: string,
      patch: UpsertGoalMeetingConfigInput,
    ) =>
      request<GoalMeetingConfig>(
        'PATCH',
        `/api/goals/${encodeURIComponent(id)}/meeting-configs/${encodeURIComponent(configId)}`,
        patch,
      ),

    deleteGoalMeetingConfig: (id: string, configId: string) =>
      request<{ deleted: boolean; config_id: string }>(
        'DELETE',
        `/api/goals/${encodeURIComponent(id)}/meeting-configs/${encodeURIComponent(configId)}`,
      ),

    listGoalMeetings: (id: string) =>
      request<GoalMeeting[]>(
        'GET',
        `/api/goals/${encodeURIComponent(id)}/meetings`,
      ),

    startGoalMeeting: (id: string, payload?: StartGoalMeetingInput) =>
      request<GoalMeeting>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/meetings/start`,
        payload ?? {},
      ),

    cancelGoalMeeting: (id: string, meetingId: string) =>
      request<GoalMeeting>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/meetings/${encodeURIComponent(meetingId)}/cancel`,
        {},
      ),

    triggerGoalPlan: (id: string) =>
      request<TriggerGoalPlanResponse>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/plan`,
        {},
      ),

    listGoalStepSubmissions: (id: string) =>
      request<GoalStepSubmission[]>(
        'GET',
        `/api/goals/${encodeURIComponent(id)}/step-submissions`,
      ),

    submitGoalStep: (id: string, payload: SubmitGoalStepInput) =>
      request<GoalStepSubmission>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/step-submissions`,
        payload,
      ),

    listGoalExperiments: (id: string) =>
      request<GoalExperiment[]>(
        'GET',
        `/api/goals/${encodeURIComponent(id)}/experiments`,
      ),

    upsertGoalExperiment: (id: string, payload: UpsertGoalExperimentInput) =>
      request<GoalExperiment>(
        'POST',
        `/api/goals/${encodeURIComponent(id)}/experiments`,
        payload,
      ),

    getHandoff: (params: {
      project?: string;
      channel?: string;
      thread_id?: string;
      item_id?: string;
      max_chars?: number;
    }) => request<HandoffPacket>('GET', `/api/handoff${buildQuery(params)}`),

    claimItem: (id: string, payload?: { lease_secs?: number; note?: string; force?: boolean }) =>
      request<WorkItem>('POST', `/api/items/${encodeURIComponent(id)}/claim`, payload ?? {}),

    releaseItem: (id: string, payload?: { next_status?: ItemStatus; force?: boolean }) =>
      request<WorkItem>('POST', `/api/items/${encodeURIComponent(id)}/release`, payload ?? {}),

    listReviews: (itemId: string) =>
      request<ReviewRecord[]>('GET', `/api/items/${encodeURIComponent(itemId)}/reviews`),

    submitReview: (
      itemId: string,
      payload: {
        head_sha: string;
        verdict: ReviewVerdict;
        summary: string;
        findings?: ReviewFinding[];
        post_to_github?: boolean;
      },
    ) =>
      request<{ review: ReviewRecord; item: WorkItem | null }>(
        'POST',
        `/api/items/${encodeURIComponent(itemId)}/reviews`,
        payload,
      ),

    updateFinding: (
      itemId: string,
      reviewId: string,
      index: number,
      payload: { state: FindingState; note?: string },
    ) =>
      request<ReviewRecord>(
        'PATCH',
        `/api/items/${encodeURIComponent(itemId)}/reviews/${encodeURIComponent(reviewId)}/findings/${index}`,
        payload,
      ),

    syncGitHub: (projectSlug?: string) =>
      request<Record<string, unknown>>('POST', '/api/github/sync', {
        project_slug: projectSlug,
      }),

    upsertProject: (payload: UpsertProjectInput) =>
      request<Project>('POST', '/api/projects', payload),

    setProjectIcon: (slug: string, payload: SetProjectIconInput) =>
      request<Project>('PUT', `/api/projects/${encodeURIComponent(slug)}/icon`, payload),

    setAgentAvatar: (agentId: string, payload: SetAgentAvatarInput) =>
      request<AgentPresence>(
        'PUT',
        `/api/agents/${encodeURIComponent(agentId)}/avatar`,
        payload,
      ),

    getGithubRepoOptions: () =>
      request<GithubRepoOptionsResponse>('GET', '/api/projects/github-repo/options'),

    createProjectWithGithubRepo: (payload: CreateGithubRepoProjectInput) =>
      request<CreateGithubRepoProjectResponse>('POST', '/api/projects/github-repo', payload),

    getDispatchStatus: (params?: { project?: string; agent_id?: string }) =>
      request<DispatchBootstrapSnapshot>('GET', `/api/dispatch/status${buildQuery(params)}`),

    getDispatchModels: () =>
      request<DispatchModelCatalogResponse>('GET', '/api/dispatch/models'),

    getDispatchConfig: () =>
      request<DispatchConfigDocumentResponse>('GET', '/api/dispatch/config'),

    /** With `check`, the hub first asks GitHub for new commits, so give it time. */
    getUpdateStatus: (check: boolean) =>
      request<UpdateStatus>('GET', `/api/update${buildQuery({ check })}`, undefined, {
        timeoutMs: 60_000,
      }),
    startUpdate: (server: boolean, devices: string[]) =>
      request<UpdateJob>('POST', '/api/update', { server, devices }, { timeoutMs: 60_000 }),

    getVoiceSetup: () => request<VoiceSetupStatus>('GET', '/api/voice/setup'),
    checkVoiceSetup: () => request<VoiceCheckReport>('POST', '/api/voice/setup/check'),

    getVoiceStatus: () => request<VoiceStatus>('GET', '/api/voice'),

    getVoiceSettings: () => request<VoiceSettings>('GET', '/api/voice/settings'),
    updateVoiceSettings: (patch: VoiceSettingsPatch) =>
      request<VoiceSettings>('PUT', '/api/voice/settings', patch),

    getAgentVoices: () => request<AgentVoices>('GET', '/api/voice/agents'),
    chooseAgentVoice: (agentId: string, voiceId: string | null) =>
      request<AgentVoices>('PUT', `/api/voice/agents/${encodeURIComponent(agentId)}`, {
        voice_id: voiceId,
      }),
    /** A WAV of the voice saying a fixed line. The hub waits up to 20 s for the worker. */
    previewAgentVoice: (agentId: string, voiceId?: string) =>
      request<ArrayBuffer>(
        'POST',
        `/api/voice/agents/${encodeURIComponent(agentId)}/preview`,
        voiceId ? { voice_id: voiceId } : {},
        { binary: true, timeoutMs: 30_000 },
      ),

    listCalls: (projectSlug: string, limit?: number) =>
      request<Call[]>(
        'GET',
        `/api/projects/${encodeURIComponent(projectSlug)}/calls${buildQuery({ limit })}`,
      ),

    startCall: (projectSlug: string, title = '') =>
      request<Call>(
        'POST',
        `/api/projects/${encodeURIComponent(projectSlug)}/calls`,
        { title },
      ),

    getCall: (id: string) =>
      request<Call>('GET', `/api/calls/${encodeURIComponent(id)}`),

    joinCall: (id: string) =>
      request<JoinCallResponse>('POST', `/api/calls/${encodeURIComponent(id)}/join`, {}),

    leaveCall: (id: string) =>
      request<Call>('POST', `/api/calls/${encodeURIComponent(id)}/leave`, {}),

    endCall: (id: string) =>
      request<Call>('POST', `/api/calls/${encodeURIComponent(id)}/end`, {}),

    getCallTranscript: (id: string, params?: { after?: number; limit?: number }) =>
      request<CallLine[]>(
        'GET',
        `/api/calls/${encodeURIComponent(id)}/transcript${buildQuery({
          after: params?.after,
          limit: params?.limit,
        })}`,
      ),

    /** Adds an uploaded image to the call's transcript. */
    shareCallScreenshot: (id: string, payload: { attachment_id: string; caption?: string }) =>
      request<CallLine>('POST', `/api/calls/${encodeURIComponent(id)}/screenshots`, payload),

    setCallActions: (id: string, enabled: boolean) =>
      request<Call>('POST', `/api/calls/${encodeURIComponent(id)}/actions`, { enabled }),

    inviteCallAgent: (id: string, agentId: string) =>
      request<Call>('POST', `/api/calls/${encodeURIComponent(id)}/agents`, {
        agent_id: agentId,
      }),

    removeCallAgent: (id: string, agentId: string) =>
      request<Call>(
        'DELETE',
        `/api/calls/${encodeURIComponent(id)}/agents/${encodeURIComponent(agentId)}`,
      ),

    callOnAgent: (id: string, agentId: string) =>
      request<Call>(
        'POST',
        `/api/calls/${encodeURIComponent(id)}/agents/${encodeURIComponent(agentId)}/call-on`,
        {},
      ),
    dismissHand: (id: string, agentId: string) =>
      request<Call>(
        'POST',
        `/api/calls/${encodeURIComponent(id)}/agents/${encodeURIComponent(agentId)}/dismiss`,
        {},
      ),
    interruptCall: (id: string) =>
      request<Call>('POST', `/api/calls/${encodeURIComponent(id)}/interrupt`, {}),

    listCallProposals: (id: string) =>
      request<CallProposal[]>('GET', `/api/calls/${encodeURIComponent(id)}/proposals`),

    createCallProposal: (id: string, payload: CreateCallProposalInput) =>
      request<CallProposal>(
        'POST',
        `/api/calls/${encodeURIComponent(id)}/proposals`,
        payload,
      ),

    editCallProposal: (id: string, proposalId: string, payload: EditCallProposalInput) =>
      request<CallProposal>(
        'PATCH',
        `/api/calls/${encodeURIComponent(id)}/proposals/${encodeURIComponent(proposalId)}`,
        payload,
      ),

    sendCallProposalFeedback: (
      id: string,
      proposalId: string,
      payload: { version: number; feedback: string },
    ) =>
      request<CallProposal>(
        'POST',
        `/api/calls/${encodeURIComponent(id)}/proposals/${encodeURIComponent(proposalId)}/feedback`,
        payload,
      ),

    approveCallProposal: (id: string, proposalId: string, version: number) =>
      request<CallProposal>(
        'POST',
        `/api/calls/${encodeURIComponent(id)}/proposals/${encodeURIComponent(proposalId)}/approve`,
        { version },
      ),

    denyCallProposal: (id: string, proposalId: string, version: number) =>
      request<CallProposal>(
        'POST',
        `/api/calls/${encodeURIComponent(id)}/proposals/${encodeURIComponent(proposalId)}/deny`,
        { version },
      ),

    validateDispatchConfig: (content: string) =>
      request<DispatchConfigValidation>('POST', '/api/dispatch/config/validate', { content }),

    saveDispatchConfig: (payload: {
      content: string;
      expected_sha256?: string;
      force?: boolean;
    }) => request<SaveDispatchConfigResponse>('PUT', '/api/dispatch/config', payload),

    setDispatchPaused: (paused: boolean) =>
      request<DispatchControl>('POST', '/api/dispatch/pause', { paused }),

    getWorkQueue: (project: string) =>
      request<WorkQueueStatus>('GET', `/api/dispatch/queue${buildQuery({ project })}`),
    startWorkQueue: (project: string, stopAt: string) =>
      request<WorkQueueStatus>('PUT', '/api/dispatch/queue', {
        project_slug: project,
        stop_at: stopAt,
      }),
    stopWorkQueue: (project: string) =>
      request<WorkQueueStatus>('DELETE', `/api/dispatch/queue${buildQuery({ project })}`),
    setWorkQueueAgentOptIn: (project: string, agentId: string, optedIn: boolean) =>
      request<WorkQueueStatus>(
        'PUT',
        `/api/dispatch/queue/agents/${encodeURIComponent(agentId)}`,
        { project_slug: project, opted_in: optedIn },
      ),

    resetSessionRoute: (routeId: string) =>
      request<SessionRoute>('POST', `/api/dispatch/routes/${encodeURIComponent(routeId)}/reset`, {}),

    setSessionRouteState: (routeId: string, state: SessionState, note?: string) =>
      request<SessionRoute>('POST', `/api/dispatch/routes/${encodeURIComponent(routeId)}/state`, {
        state,
        note,
      }),

    listAgentDispatchSettings: () =>
      request<AgentDispatchSettings[]>('GET', '/api/dispatch/agents'),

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
    ) =>
      request<AgentDispatchSettings>(
        'PATCH',
        `/api/dispatch/agents/${encodeURIComponent(agentId)}`,
        patch,
      ),

    listProjectDispatchSettings: () =>
      request<ProjectDispatchSettings[]>('GET', '/api/dispatch/projects'),

    updateProjectDispatchSettings: (slug: string, patch: ProjectDispatchSettingsPatch) =>
      request<ProjectDispatchSettings>(
        'PATCH',
        `/api/dispatch/projects/${encodeURIComponent(slug)}`,
        patch,
      ),

    getTaskSync: (slug: string) =>
      request<TaskSyncStatus>('GET', `/api/projects/${encodeURIComponent(slug)}/task-sync`),

    syncTasksNow: (slug: string) =>
      request<TaskSyncStatus>('POST', `/api/projects/${encodeURIComponent(slug)}/task-sync`, {}),

    resetTaskSync: (slug: string) =>
      request<TaskSyncStatus>(
        'POST',
        `/api/projects/${encodeURIComponent(slug)}/task-sync/reset`,
        {},
      ),

    getConfigSnippets: (project?: string) =>
      request<ConfigSnippetsResponse>('GET', `/api/config-snippets${buildQuery({ project })}`),

    getReleases: (project?: string) =>
      request<ReleasesResponse>('GET', `/api/releases${buildQuery({ project })}`),

    markReleaseSeen: (version: string) =>
      request<MarkReleaseSeenResponse>(
        'POST',
        `/api/releases/${encodeURIComponent(version)}/seen`,
        {},
      ),

    getAgentTelemetry: (project?: string) =>
      request<AgentTelemetryResponse>('GET', `/api/telemetry/agents${buildQuery({ project })}`),

    getBuildLeases: () => request<BuildLeaseSnapshot>('GET', '/api/leases'),

    releaseBuildLease: (id: string) =>
      request<{ released: boolean; snapshot: BuildLeaseSnapshot }>(
        'DELETE',
        `/api/leases/${encodeURIComponent(id)}`,
      ),

    listRuns: (params?: {
      project?: string;
      scope_key?: string;
      agent_id?: string;
      state?: DispatchRunState;
      active?: boolean;
      limit?: number;
    }) => request<{ runs: DispatchRun[] }>('GET', `/api/runs${buildQuery(params)}`),

    getRun: (id: string, params?: { after_seq?: number; limit?: number }) =>
      request<RunDetailResponse>(
        'GET',
        `/api/runs/${encodeURIComponent(id)}${buildQuery(params)}`,
      ),

    cancelRun: (id: string) =>
      request<{ run: DispatchRun }>('POST', `/api/runs/${encodeURIComponent(id)}/cancel`, {}),

    steerRun: (id: string, payload: { text: string; mode: SteerMode }) =>
      request<{ run: DispatchRun; queued_run?: DispatchRun | null; message?: Message }>(
        'POST',
        `/api/runs/${encodeURIComponent(id)}/steer`,
        payload,
      ),

    listSubagents: (params?: { project?: string; active_only?: boolean; limit?: number }) =>
      request<{ subagents: SubagentTask[] }>('GET', `/api/subagents${buildQuery(params)}`),

    cancelSubagent: (id: string, reason?: string) =>
      request<{ subagent: SubagentTask }>(
        'POST',
        `/api/subagents/${encodeURIComponent(id)}/cancel`,
        reason !== undefined ? { reason } : {},
      ),

    getAgentStats: (agentId: string, days = 7) =>
      request<AgentRunStats>(
        'GET',
        `/api/agents/${encodeURIComponent(agentId)}/stats${buildQuery({ days })}`,
      ),

    listProjectSkills: (slug: string, opts?: { signal?: AbortSignal }) =>
      request<ProjectSkillsResponse>(
        'GET',
        `/api/projects/${encodeURIComponent(slug)}/skills`,
        undefined,
        { signal: opts?.signal },
      ),

    createProjectSkill: (slug: string, payload: CreateProjectSkillInput) =>
      request<ProjectSkill>(
        'POST',
        `/api/projects/${encodeURIComponent(slug)}/skills`,
        payload,
      ),

    updateProjectSkill: (id: string, patch: UpdateProjectSkillInput) =>
      request<ProjectSkill>(
        'PATCH',
        `/api/skills/${encodeURIComponent(id)}`,
        patch,
      ),

    deleteProjectSkill: (id: string) =>
      request<{ deleted: boolean; skill_id: string; project_slug: string }>(
        'DELETE',
        `/api/skills/${encodeURIComponent(id)}`,
      ),

    listGlobalSkills: (opts?: { signal?: AbortSignal }) =>
      request<GlobalSkillsResponse>('GET', '/api/skills/global', undefined, {
        signal: opts?.signal,
      }),

    createGlobalSkill: (payload: CreateProjectSkillInput) =>
      request<ProjectSkill>('POST', '/api/skills/global', payload),

    overrideProjectSkill: (
      slug: string,
      skillId: string,
      payload: ProjectSkillOverrideInput,
    ) =>
      request<ProjectSkillOverride>(
        'PATCH',
        `/api/projects/${encodeURIComponent(slug)}/skills/${encodeURIComponent(skillId)}/override`,
        payload,
      ),

    testProjectSkillTriggers: (
      slug: string,
      payload: SkillTriggerTestInput,
      opts?: { signal?: AbortSignal },
    ) =>
      request<SkillTriggerTestResponse>(
        'POST',
        `/api/projects/${encodeURIComponent(slug)}/skills/test-triggers`,
        payload,
        { signal: opts?.signal },
      ),

    reindexProjectSkills: (slug: string, opts?: { signal?: AbortSignal }) =>
      request<SkillReindexResponse>(
        'POST',
        `/api/projects/${encodeURIComponent(slug)}/skills/reindex`,
        {},
        { signal: opts?.signal },
      ),

    runProjectSkillEvals: (
      slug: string,
      payload?: RunProjectSkillEvalsInput,
      opts?: { signal?: AbortSignal },
    ) =>
      request<ProjectSkillEvalReport>(
        'POST',
        `/api/projects/${encodeURIComponent(slug)}/skills/eval`,
        payload ?? {},
        { signal: opts?.signal, timeoutMs: 30_000 },
      ),

    listProjectSkillRegistries: (slug: string, opts?: { signal?: AbortSignal }) =>
      request<ExternalSkillRegistriesResponse>(
        'GET',
        `/api/projects/${encodeURIComponent(slug)}/skills/registries`,
        undefined,
        { signal: opts?.signal },
      ),

    createProjectSkillRegistry: (slug: string, payload: CreateExternalSkillRegistryInput) =>
      request<ExternalSkillRegistry>(
        'POST',
        `/api/projects/${encodeURIComponent(slug)}/skills/registries`,
        payload,
      ),

    createGlobalSkillRegistry: (payload: CreateExternalSkillRegistryInput) =>
      request<ExternalSkillRegistry>('POST', '/api/skills/registries/global', payload),

    updateSkillRegistry: (id: string, patch: UpdateExternalSkillRegistryInput) =>
      request<ExternalSkillRegistry>(
        'PATCH',
        `/api/skills/registries/${encodeURIComponent(id)}`,
        patch,
      ),

    deleteSkillRegistry: (id: string) =>
      request<{ deleted: boolean }>(
        'DELETE',
        `/api/skills/registries/${encodeURIComponent(id)}`,
      ),

    syncSkillRegistry: (id: string, opts?: { signal?: AbortSignal }) =>
      request<SyncExternalSkillRegistryResponse>(
        'POST',
        `/api/skills/registries/${encodeURIComponent(id)}/sync`,
        {},
        { signal: opts?.signal, timeoutMs: 60_000 },
      ),

    promotePlaybookToSkill: (
      slug: string,
      memoryId: string,
      payload: PromotePlaybookToSkillInput,
      opts?: { signal?: AbortSignal },
    ) =>
      request<PromotePlaybookToSkillResponse>(
        'POST',
        `/api/projects/${encodeURIComponent(slug)}/memories/${encodeURIComponent(memoryId)}/promote-to-skill`,
        payload,
        { signal: opts?.signal },
      ),

    listProjectMemories: (projectSlug: string) =>
      request<ProjectMemoriesResponse>(
        'GET',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories`,
      ),

    createProjectMemory: (projectSlug: string, input: CreateProjectMemoryInput) =>
      request<ProjectMemory>(
        'POST',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories`,
        input,
      ),

    updateProjectMemory: (id: string, patch: UpdateProjectMemoryInput) =>
      request<ProjectMemory>(
        'PATCH',
        `/api/memories/${encodeURIComponent(id)}`,
        patch,
      ),

    deleteProjectMemory: (id: string) =>
      request<{ deleted: boolean; memory_id?: string; project_slug?: string }>(
        'DELETE',
        `/api/memories/${encodeURIComponent(id)}`,
      ),

    updateProjectMemorySettings: (
      projectSlug: string,
      patch: UpdateProjectMemorySettingsInput,
    ) =>
      request<ProjectMemorySettings>(
        'PATCH',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories/settings`,
        patch,
      ),

    resolvePinnedBudgetOverflow: (
      projectSlug: string,
      body: ResolvePinnedBudgetOverflowInput,
    ) =>
      request<ResolvePinnedBudgetOverflowResponse>(
        'POST',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories/pinned-budget/resolve`,
        body,
      ),

    testProjectMemoryRecall: (projectSlug: string, payload: MemoryRecallRequest) =>
      request<MemoryRecallResponse>(
        'POST',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories/recall`,
        payload,
      ),

    reindexProjectMemories: (projectSlug: string) =>
      request<MemoryReindexResponse>(
        'POST',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories/reindex`,
        {},
        { timeoutMs: 60_000 },
      ),

    exportProjectMemories: (projectSlug: string) =>
      request<MemoryExportResponse | string>(
        'GET',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories/export`,
      ),

    importProjectMemories: (projectSlug: string, payload: MemoryImportInput) =>
      request<MemoryImportResponse>(
        'POST',
        `/api/projects/${encodeURIComponent(projectSlug)}/memories/import`,
        payload,
        { timeoutMs: 60_000 },
      ),

    listRunMemories: (runId: string, opts?: { signal?: AbortSignal }) =>
      request<MemoryRecallLogEntry[] | { memories: MemoryRecallLogEntry[] }>(
        'GET',
        `/api/runs/${encodeURIComponent(runId)}/memories`,
        undefined,
        { signal: opts?.signal },
      ),

    listRunContextTrace: (runId: string, opts?: { signal?: AbortSignal }) =>
      request<RunContextTraceResponse>(
        'GET',
        `/api/runs/${encodeURIComponent(runId)}/context-trace`,
        undefined,
        { signal: opts?.signal },
      ),

    listProjectHookSettings: (projectSlug: string, opts?: { signal?: AbortSignal }) =>
      request<ProjectHooksSettingsResponse>(
        'GET',
        `/api/projects/${encodeURIComponent(projectSlug)}/hooks/settings`,
        undefined,
        { signal: opts?.signal },
      ),

    updateProjectHookSetting: (
      projectSlug: string,
      hookId: string,
      patch: UpdateProjectHookSettingInput,
    ) =>
      request<ProjectHookDescriptor>(
        'PATCH',
        `/api/projects/${encodeURIComponent(projectSlug)}/hooks/settings/${encodeURIComponent(hookId)}`,
        patch,
      ),

    listVerifications: (params?: {
      project_slug?: string;
      sha?: string;
      suite?: string;
      limit?: number;
    }) =>
      request<VerificationRun[]>('GET', `/api/verifications${buildQuery(params)}`),

    getVerification: (id: string) =>
      request<VerificationRun>('GET', `/api/verifications/${encodeURIComponent(id)}`),

    triggerVerifications: (payload: {
      project_slug: string;
      sha: string;
      suites?: string[];
      force?: boolean;
    }) => request<TriggerVerificationsResponse>('POST', '/api/verifications', payload),

    listAutopilots: (project?: string) =>
      request<AutopilotRule[]>('GET', `/api/autopilots${buildQuery({ project })}`),

    listAutopilotRecipes: (project: string) =>
      request<AutopilotRecipeCatalog>('GET', `/api/autopilots/recipes${buildQuery({ project })}`),

    onboardAutopilots: (payload: OnboardAutopilotsInput) =>
      request<OnboardAutopilotsResponse>('POST', '/api/autopilots/onboard', payload),

    createAutopilot: (payload: CreateAutopilotRuleInput) =>
      request<AutopilotRule>('POST', '/api/autopilots', payload),

    updateAutopilot: (id: string, patch: UpdateAutopilotRuleInput) =>
      request<AutopilotRule>('PATCH', `/api/autopilots/${encodeURIComponent(id)}`, patch),

    deleteAutopilot: (id: string) =>
      request<{ deleted: boolean; rule_id: string; project_slug: string }>(
        'DELETE',
        `/api/autopilots/${encodeURIComponent(id)}`,
      ),

    runAutopilotNow: (id: string) =>
      request<{ run: AutopilotRun; rule: AutopilotRule }>(
        'POST',
        `/api/autopilots/${encodeURIComponent(id)}/run`,
        {},
      ),

    listAutopilotRuns: (id: string, limit = 25) =>
      request<AutopilotRun[]>(
        'GET',
        `/api/autopilots/${encodeURIComponent(id)}/runs${buildQuery({ limit })}`,
      ),

    getNotificationPrefs: () =>
      request<NotificationsSettingsResponse>('GET', '/api/notifications/prefs'),

    updateNotificationPrefs: (
      patch: Partial<
        Pick<
          NotificationPreferences,
          'enabled' | 'direct_mentions' | 'followed_threads' | 'prs_merged' | 'needs_you'
        >
      >,
    ) => request<NotificationsSettingsResponse>('PATCH', '/api/notifications/prefs', patch),

    registerPushDevice: (payload: {
      platform: 'ios' | 'android' | 'web';
      device_token: string;
      bundle_id: string;
      sandbox: boolean;
      device_name?: string;
    }) => request<RedactedPushDevice>('POST', '/api/push/devices', payload),

    unregisterPushDevice: (deviceToken: string) =>
      request<{ removed: boolean }>(
        'DELETE',
        `/api/push/devices${buildQuery({ device_token: deviceToken })}`,
      ),

    sendTestPush: () => request<TestPushReport>('POST', '/api/push/test', {}),

    listChannels: (project: string) =>
      request<ProjectChannel[]>('GET', `/api/channels${buildQuery({ project })}`),

    createChannel: (projectSlug: string, name: string) =>
      request<ProjectChannel>('POST', '/api/channels', {
        project_slug: projectSlug,
        name,
      }),

    searchChat: (params: {
      project?: string;
      q: string;
      scope?: SearchScope;
      limit?: number;
      signal?: AbortSignal;
    }) =>
      request<ChatSearchResponse>(
        'GET',
        `/api/search${buildQuery({
          project: params.project,
          q: params.q,
          scope: params.scope,
          limit: params.limit,
        })}`,
        undefined,
        { signal: params.signal, timeoutMs: 8_000 },
      ),

    polishDictation: (
      payload: DictationPolishRequest,
      opts?: { signal?: AbortSignal; timeoutMs?: number },
    ) =>
      request<DictationPolishResponse>('POST', '/api/dictation/polish', payload, {
        signal: opts?.signal,
        timeoutMs: opts?.timeoutMs ?? 5_000,
      }),
  };
}

export type BridgeApiClient = ReturnType<typeof createBridgeApi>;
