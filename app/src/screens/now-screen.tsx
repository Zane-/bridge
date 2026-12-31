import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { ApprovalCard } from '@/components/approval-card';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import {
  BridgeFilterActiveTags,
  BridgeFilterDropdown,
  type BridgeFilterSection,
} from '@/components/bridge-filter-dropdown';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { BuildPoolCard } from '@/components/build-pool-card';
import { ConflictRadarCard } from '@/components/conflict-radar-card';
import { DefaultBranchCiBanner } from '@/components/default-branch-ci-banner';
import { Icon, type IconName } from '@/components/icon';
import { isRunActive, LiveRunCard } from '@/components/live-run-card';
import { RelativeTime } from '@/components/relative-time';
import { ReviewMarksRow } from '@/components/review-marks-row';
import { SubagentsStrip } from '@/components/subagents-strip';
import {
  buildItemStatusMap,
  classifyModel,
  formatDurationRemaining,
  formatRelativeTime,
  formatStatusLabel,
  itemNeedsOperator,
  PRIORITY_ORDER,
  shortSha,
} from '@/lib/format';
import {
  buildProjectApprovalsFingerprint,
  DEFAULT_NEEDS_YOU_KIND,
  DEFAULT_NEEDS_YOU_STATUS,
  emptyNeedsYouFilterMessage,
  filterNeedsYouView,
  isNeedsYouFilterActive,
  NEEDS_YOU_HISTORY_LIMIT,
  NEEDS_YOU_KIND_OPTIONS,
  NEEDS_YOU_STATUS_OPTIONS,
  needsYouStatusIncludesResolved,
  type NeedsYouKindFilter,
  type NeedsYouStatusFilter,
} from '@/lib/needs-you-filters';
import { findSubagentForScope, resolveAgentDisplayName } from '@/lib/run-lifecycle';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AgentTelemetry,
  ApprovalRequest,
  DerivedAgentState,
  DispatchRun,
  SessionRoute,
} from '@/types/bridge';

type ActivityTab = 'needs_you' | 'sessions';
type SessionFilter = 'all' | 'in_progress' | 'completed' | 'failed' | 'cancelled';

function telemetryMeta(state: DerivedAgentState): {
  label: string;
  tone: BadgeTone;
  icon: IconName;
  onlineDot: boolean;
} {
  switch (state) {
    case 'working':
      return { label: 'Working', tone: 'accent', icon: 'now', onlineDot: true };
    case 'needs_input':
      return { label: 'Needs input', tone: 'warning', icon: 'alert', onlineDot: true };
    case 'silent':
      return { label: 'No signal', tone: 'warning', icon: 'alert', onlineDot: false };
    case 'listening':
      return { label: 'Listening', tone: 'success', icon: 'clock', onlineDot: true };
    case 'idle':
      return { label: 'Idle', tone: 'neutral', icon: 'clock', onlineDot: false };
    case 'offline':
    default:
      return { label: 'Offline', tone: 'neutral', icon: 'clock', onlineDot: false };
  }
}

function formatScopeLabel(scopeKey: string): string {
  if (scopeKey.startsWith('pr:')) return `PR #${scopeKey.slice(3)}`;
  if (scopeKey.startsWith('channel:')) return `#${scopeKey.slice(8)}`;
  if (scopeKey.startsWith('thread:')) return `Thread ${scopeKey.slice(7, 15)}`;
  if (scopeKey.startsWith('item:')) return `Item ${scopeKey.slice(5, 13)}`;
  if (scopeKey.startsWith('subagent:')) return 'Subagent';
  return scopeKey;
}

function matchesSessionSelection(run: DispatchRun, selected: string[]): boolean {
  if (selected.includes('all') || selected.length === 0) return true;
  for (const filter of selected) {
    if (filter === 'in_progress' && isRunActive(run.state)) return true;
    if (filter === 'completed' && run.state === 'succeeded') return true;
    if (filter === 'failed' && (run.state === 'failed' || run.state === 'timed_out')) return true;
    if (filter === 'cancelled' && (run.state === 'cancelled' || run.state === 'retired')) return true;
  }
  return false;
}

function emptySessionMessage(selected: string[]): { title: string; subtitle: string } {
  const single = selected.length === 1 ? selected[0] : 'multi';
  switch (single) {
    case 'in_progress':
      return {
        title: 'No sessions in progress',
        subtitle: 'Mention an agent or assign a task to start a new session.',
      };
    case 'completed':
      return {
        title: 'No completed sessions yet',
        subtitle: 'Finished agent sessions will appear here.',
      };
    case 'failed':
      return {
        title: 'No failed sessions',
        subtitle: 'Sessions that fail or time out show up here for inspection.',
      };
    case 'cancelled':
      return {
        title: 'No cancelled sessions',
        subtitle: 'Cancelled or retired sessions appear here.',
      };
    case 'multi':
      return {
        title: 'No matching sessions',
        subtitle: 'Try adjusting the session status filter above.',
      };
    case 'all':
    default:
      return {
        title: 'No agent sessions yet',
        subtitle: 'Sessions appear here as agents pick up mentions, reviews, and tasks.',
      };
  }
}

export function NowScreen() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const {
    api,
    agents,
    humanMembersById,
    approvals,
    pendingApprovals: allPendingApprovals,
    caller,
    items,
    locks,
    threads,
    reviewSummaries,
    dispatchControl,
    sessionRoutes,
    activeRuns,
    subagents,
    listRuns,
    agentTelemetry,
    refreshAgentTelemetry,
    refreshBuildLeases,
    refreshSubagents,
    setDispatchPaused,
    resetSessionRoute,
    loading,
    lastSyncedAt,
    refreshAll,
    activeProject,
    activeProjectSlug,
    bridges,
    copyText,
    showToast,
  } = useBridgeStore();

  const [activeTab, setActiveTab] = useState<ActivityTab>('sessions');
  const [sessionFilters, setSessionFilters] = useState<string[]>(['all']);
  const [needsYouStatus, setNeedsYouStatus] =
    useState<NeedsYouStatusFilter>(DEFAULT_NEEDS_YOU_STATUS);
  const [needsYouKind, setNeedsYouKind] = useState<NeedsYouKindFilter>(DEFAULT_NEEDS_YOU_KIND);
  const [historyApprovals, setHistoryApprovals] = useState<ApprovalRequest[]>([]);
  const [historyLoadedProject, setHistoryLoadedProject] = useState<string | null>(null);
  const [historyLoading, setHistoryLoading] = useState(false);
  const [historyError, setHistoryError] = useState<string | null>(null);
  const [togglingPause, setTogglingPause] = useState(false);
  const [confirmingPause, setConfirmingPause] = useState(false);
  const [resettingRouteId, setResettingRouteId] = useState<string | null>(null);
  const settledProjectRef = useRef<string | null>(null);
  const userSelectedRef = useRef(false);

  const effectiveProjectSlug = (activeProject?.slug || activeProjectSlug || '').trim();
  const activeProjectSlugRef = useRef<string>(effectiveProjectSlug);
  const historyReqSeqRef = useRef<number>(0);
  const historyAbortRef = useRef<AbortController | null>(null);
  const historyLoadedProjectRef = useRef<string | null>(null);
  const statusNeedsHistory = needsYouStatusIncludesResolved(needsYouStatus);

  const fetchHistoryApprovals = useCallback(
    async (slug: string, opts?: { silent?: boolean }) => {
      const trimmed = slug.trim();
      if (!trimmed) {
        historyReqSeqRef.current += 1;
        historyAbortRef.current?.abort();
        historyAbortRef.current = null;
        historyLoadedProjectRef.current = null;
        setHistoryApprovals([]);
        setHistoryLoadedProject(null);
        setHistoryLoading(false);
        setHistoryError(null);
        return;
      }
      const seq = ++historyReqSeqRef.current;
      historyAbortRef.current?.abort();
      const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
      historyAbortRef.current = controller;
      if (!opts?.silent) {
        setHistoryLoading(true);
      }
      setHistoryError(null);
      try {
        const fetched = await api.listApprovals({
          project_slug: trimmed,
          limit: NEEDS_YOU_HISTORY_LIMIT,
          signal: controller?.signal,
        });
        if (seq !== historyReqSeqRef.current || activeProjectSlugRef.current !== trimmed) {
          return;
        }
        const scoped = Array.isArray(fetched)
          ? fetched.filter((a) => a.project_slug === trimmed)
          : [];
        historyLoadedProjectRef.current = trimmed;
        setHistoryApprovals(scoped);
        setHistoryLoadedProject(trimmed);
      } catch (err) {
        if (seq !== historyReqSeqRef.current || activeProjectSlugRef.current !== trimmed) {
          return;
        }
        if (err instanceof Error && err.name === 'AbortError') {
          return;
        }
        setHistoryError(err instanceof Error ? err.message : 'Failed to load recent decisions');
      } finally {
        if (seq === historyReqSeqRef.current && activeProjectSlugRef.current === trimmed) {
          setHistoryLoading(false);
        }
      }
    },
    [api],
  );

  // Guard project switches: cancel stale in-flight history fetches and reset history state cleanly.
  useEffect(() => {
    activeProjectSlugRef.current = effectiveProjectSlug;
    historyReqSeqRef.current += 1;
    historyAbortRef.current?.abort();
    historyAbortRef.current = null;
    historyLoadedProjectRef.current = null;
    setHistoryApprovals([]);
    setHistoryLoadedProject(null);
    setHistoryLoading(false);
    setHistoryError(null);
  }, [effectiveProjectSlug]);

  useEffect(() => {
    return () => {
      historyReqSeqRef.current += 1;
      historyAbortRef.current?.abort();
      historyAbortRef.current = null;
    };
  }, []);

  const projectApprovalsFingerprint = useMemo(
    () => buildProjectApprovalsFingerprint(approvals, effectiveProjectSlug),
    [approvals, effectiveProjectSlug],
  );

  // Fetch project-scoped approval history whenever a non-pending status filter is active,
  // and refresh automatically when store approvals update (e.g., right after answering a card).
  useEffect(() => {
    if (!statusNeedsHistory) {
      historyReqSeqRef.current += 1;
      historyAbortRef.current?.abort();
      historyAbortRef.current = null;
      setHistoryLoading(false);
      setHistoryError(null);
      return;
    }
    if (!effectiveProjectSlug) return;
    const silent = historyLoadedProjectRef.current === effectiveProjectSlug;
    void fetchHistoryApprovals(effectiveProjectSlug, { silent });
  }, [
    effectiveProjectSlug,
    fetchHistoryApprovals,
    projectApprovalsFingerprint,
    statusNeedsHistory,
  ]);

  useEffect(() => {
    void listRuns({
      project: activeProject?.slug,
      limit: 40,
    }).catch(() => {});
    void refreshBuildLeases();
    void refreshSubagents({ project: activeProject?.slug });
  }, [activeProject?.slug, listRuns, refreshBuildLeases, refreshSubagents]);

  // Refresh server-derived telemetry, host load, and subagents every 30s even with zero new SSE traffic.
  useEffect(() => {
    const timer = setInterval(() => {
      void refreshAgentTelemetry();
      void refreshBuildLeases();
      void refreshSubagents({ project: activeProject?.slug });
    }, 30_000);
    return () => clearInterval(timer);
  }, [activeProject?.slug, refreshAgentTelemetry, refreshBuildLeases, refreshSubagents]);

  const handleRefresh = useCallback(async () => {
    const tasks: Promise<unknown>[] = [
      refreshAll(),
      listRuns({ project: activeProject?.slug, limit: 40 }).catch(() => {}),
      refreshBuildLeases(),
      refreshSubagents({ project: activeProject?.slug }),
    ];
    if (statusNeedsHistory && effectiveProjectSlug) {
      tasks.push(fetchHistoryApprovals(effectiveProjectSlug, { silent: true }));
    }
    await Promise.all(tasks);
  }, [
    activeProject?.slug,
    effectiveProjectSlug,
    fetchHistoryApprovals,
    listRuns,
    refreshAll,
    refreshBuildLeases,
    refreshSubagents,
    statusNeedsHistory,
  ]);

  const projectSessions = useMemo(() => {
    return activeRuns.filter(
      (r) => !activeProject?.slug || r.project_slug === activeProject.slug,
    );
  }, [activeProject?.slug, activeRuns]);

  const inProgressSessions = useMemo(
    () => projectSessions.filter((r) => isRunActive(r.state)),
    [projectSessions],
  );
  const completedSessions = useMemo(
    () => projectSessions.filter((r) => r.state === 'succeeded'),
    [projectSessions],
  );
  const failedSessions = useMemo(
    () => projectSessions.filter((r) => r.state === 'failed' || r.state === 'timed_out'),
    [projectSessions],
  );
  const cancelledSessions = useMemo(
    () => projectSessions.filter((r) => r.state === 'cancelled' || r.state === 'retired'),
    [projectSessions],
  );

  const filteredSessions = useMemo(
    () => projectSessions.filter((r) => matchesSessionSelection(r, sessionFilters)),
    [projectSessions, sessionFilters],
  );

  const itemStatusById = useMemo(() => buildItemStatusMap(items), [items]);

  const needsYouItems = useMemo(() => {
    const slug = activeProject?.slug;
    return items
      .filter(
        (item) =>
          (!slug || item.project_slug === slug) &&
          itemNeedsOperator(item, reviewSummaries[item.id], itemStatusById),
      )
      .sort((a, b) => {
        const pa = PRIORITY_ORDER[a.priority] ?? 9;
        const pb = PRIORITY_ORDER[b.priority] ?? 9;
        if (pa !== pb) return pa - pb;
        return b.updated_at.localeCompare(a.updated_at);
      });
  }, [activeProject?.slug, itemStatusById, items, reviewSummaries]);

  const liveTelemetry: AgentTelemetry[] = useMemo(() => {
    if (agentTelemetry.length > 0) return agentTelemetry;
    return agents.map((a) => ({
      agent_id: a.agent_id,
      display_name: a.display_name || a.agent_id,
      model: a.model,
      environment: a.environment,
      avatar_url: a.avatar_url,
      state: a.online ? 'idle' : 'offline',
      stale: false,
      reason: `Last seen ${formatRelativeTime(a.last_seen_at)}`,
      last_event_kind: 'presence',
      last_event_at: a.last_seen_at,
      last_event_age_secs: null,
      active_scope: null,
      claimed_items: 0,
      held_locks: 0,
      running_runs: 0,
      needs_input_routes: 0,
      review_queue_count: 0,
      listening: false,
    }));
  }, [agentTelemetry, agents]);

  const activeAgentCount = useMemo(
    () => liveTelemetry.filter((a) => a.state === 'working' || a.state === 'listening').length,
    [liveTelemetry],
  );

  const staleAgentCount = useMemo(
    () => liveTelemetry.filter((a) => a.stale).length,
    [liveTelemetry],
  );

  const pendingApprovals = useMemo(() => {
    const slug = activeProject?.slug;
    const fromGlobal = allPendingApprovals.filter(
      (a) => a.state === 'pending' && (!slug || a.project_slug === slug),
    );
    if (fromGlobal.length > 0 || allPendingApprovals.length > 0) {
      return fromGlobal;
    }
    return approvals.filter(
      (a) => a.state === 'pending' && (!slug || a.project_slug === slug),
    );
  }, [activeProject?.slug, allPendingApprovals, approvals]);

  const totalPendingApprovals = pendingApprovals.length;

  const needsInputRoutes = useMemo(() => {
    const slug = activeProject?.slug;
    return sessionRoutes.filter(
      (r) => r.state === 'needs_input' && (!slug || r.project_slug === slug),
    );
  }, [activeProject?.slug, sessionRoutes]);

  const filteredNeedsYou = useMemo(
    () =>
      filterNeedsYouView({
        projectSlug: effectiveProjectSlug || null,
        status: needsYouStatus,
        kind: needsYouKind,
        pendingApprovals,
        historyApprovals,
        storeApprovals: approvals,
        needsYouItems,
        needsInputRoutes,
      }),
    [
      approvals,
      effectiveProjectSlug,
      historyApprovals,
      needsInputRoutes,
      needsYouItems,
      needsYouKind,
      needsYouStatus,
      pendingApprovals,
    ],
  );

  // CRITICAL: Tab badge & hero pending count remain strictly pending items only.
  const totalNeedsYou = filteredNeedsYou.pendingBadgeCount;
  const isNeedsYouFiltered = isNeedsYouFilterActive(needsYouStatus, needsYouKind);
  const historyLoadedForCurrentProject =
    Boolean(effectiveProjectSlug) && historyLoadedProject === effectiveProjectSlug;

  const handleResetNeedsYouFilters = useCallback(() => {
    setNeedsYouStatus(DEFAULT_NEEDS_YOU_STATUS);
    setNeedsYouKind(DEFAULT_NEEDS_YOU_KIND);
  }, []);

  const needsYouFilterSections = useMemo<BridgeFilterSection[]>(
    () => [
      {
        id: 'status',
        label: 'Status',
        multi: false,
        selected: [needsYouStatus],
        defaultValue: [DEFAULT_NEEDS_YOU_STATUS],
        onChange: (next) =>
          setNeedsYouStatus((next[0] as NeedsYouStatusFilter) ?? DEFAULT_NEEDS_YOU_STATUS),
        options: NEEDS_YOU_STATUS_OPTIONS.map((opt) => ({
          id: opt.id,
          label: opt.label,
          icon: opt.icon,
          tone: opt.tone,
          count:
            opt.id === 'pending' || historyLoadedForCurrentProject
              ? filteredNeedsYou.statusCounts[opt.id]
              : undefined,
        })),
      },
      {
        id: 'kind',
        label: 'Kind',
        multi: false,
        selected: [needsYouKind],
        defaultValue: [DEFAULT_NEEDS_YOU_KIND],
        onChange: (next) =>
          setNeedsYouKind((next[0] as NeedsYouKindFilter) ?? DEFAULT_NEEDS_YOU_KIND),
        options: NEEDS_YOU_KIND_OPTIONS.map((opt) => ({
          id: opt.id,
          label: opt.label,
          icon: opt.icon,
          tone: opt.tone,
          count:
            !statusNeedsHistory || historyLoadedForCurrentProject
              ? filteredNeedsYou.kindCounts[opt.id]
              : undefined,
        })),
      },
    ],
    [
      filteredNeedsYou.kindCounts,
      filteredNeedsYou.statusCounts,
      historyLoadedForCurrentProject,
      needsYouKind,
      needsYouStatus,
      statusNeedsHistory,
    ],
  );

  const emptyNeedsYou = useMemo(
    () => emptyNeedsYouFilterMessage(needsYouStatus, needsYouKind),
    [needsYouKind, needsYouStatus],
  );

  const projectScopeKey = activeProject?.slug ?? '__all__';

  // Reset tab latch when switching projects so each project opens on Sessions by default,
  // or Needs You when something actually needs attention.
  useEffect(() => {
    settledProjectRef.current = null;
    userSelectedRef.current = false;
  }, [projectScopeKey]);

  useEffect(() => {
    if (userSelectedRef.current || settledProjectRef.current === projectScopeKey) {
      return;
    }
    if (totalNeedsYou > 0) {
      setActiveTab('needs_you');
      settledProjectRef.current = projectScopeKey;
    } else if (lastSyncedAt) {
      setActiveTab('sessions');
      settledProjectRef.current = projectScopeKey;
    }
  }, [lastSyncedAt, projectScopeKey, totalNeedsYou]);

  const handleSelectTab = useCallback(
    (tab: ActivityTab) => {
      userSelectedRef.current = true;
      settledProjectRef.current = projectScopeKey;
      setActiveTab(tab);
    },
    [projectScopeKey],
  );

  const heroTitle =
    totalNeedsYou === 0
      ? 'Nothing needs you'
      : totalNeedsYou === 1
        ? '1 thing needs you'
        : `${totalNeedsYou} things need you`;

  const heroSubtitle =
    totalNeedsYou === 0
      ? `${activeAgentCount} active${staleAgentCount > 0 ? ` · ${staleAgentCount} silent` : ''} · ${inProgressSessions.length} ${inProgressSessions.length === 1 ? 'session' : 'sessions'} in progress${activeProject ? ` in ${activeProject.name}` : ''}`
      : totalPendingApprovals > 0 && needsYouItems.length > 0
        ? `${totalPendingApprovals} pending ${totalPendingApprovals === 1 ? 'decision' : 'decisions'} and ${needsYouItems.length} blocked ${needsYouItems.length === 1 ? 'item' : 'items'}.`
        : totalPendingApprovals > 0
          ? 'Pending approval cards awaiting your decision.'
          : needsYouItems.length > 0
            ? 'Blocked items need your attention.'
            : 'An agent session needs your input.';

  const findAgent = (id?: string | null) =>
    id ? agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()) : undefined;

  const isAdmin = caller?.role === 'admin';

  // Someone else may pause while the question is open; asking again later must start fresh.
  useEffect(() => {
    if (dispatchControl.paused) setConfirmingPause(false);
  }, [dispatchControl.paused]);

  const applyPaused = async (paused: boolean) => {
    if (togglingPause) return;
    setTogglingPause(true);
    try {
      await setDispatchPaused(paused);
      setConfirmingPause(false);
    } catch (err) {
      showToast(
        err instanceof Error
          ? err.message
          : paused
            ? 'Failed to pause agents'
            : 'Failed to resume agents',
        'danger',
      );
    } finally {
      setTogglingPause(false);
    }
  };

  const handleResetRoute = async (route: SessionRoute) => {
    if (resettingRouteId) return;
    setResettingRouteId(route.id);
    try {
      await resetSessionRoute(route.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to reset session', 'danger');
    } finally {
      setResettingRouteId(null);
    }
  };

  const scopeTitleForRoute = (route: SessionRoute): string => {
    if (route.scope_key.startsWith('thread:')) {
      const tid = route.scope_key.slice(7);
      const found = threads.find((t) => t.id === tid);
      if (found) return found.title;
    }
    if (route.scope_key.startsWith('subagent:')) {
      const matched = findSubagentForScope(route.scope_key, subagents);
      if (matched) {
        const parentDisplay = resolveAgentDisplayName(
          matched.parent_agent_id,
          agents,
          humanMembersById,
        );
        return `Subagent · from ${parentDisplay}`;
      }
      return 'Subagent';
    }
    return formatScopeLabel(route.scope_key);
  };

  const openRouteTarget = (route: SessionRoute) => {
    if (route.scope_key.startsWith('thread:')) {
      router.push(`/thread/${encodeURIComponent(route.scope_key.slice(7))}`);
    } else if (route.scope_key.startsWith('item:')) {
      router.push(`/item/${encodeURIComponent(route.scope_key.slice(5))}`);
    }
  };

  const sessionFilterSections = useMemo<BridgeFilterSection[]>(
    () => [
      {
        id: 'status',
        label: 'Status',
        multi: true,
        selected: sessionFilters,
        defaultValue: ['all'],
        catchAllIds: ['all'],
        onChange: setSessionFilters,
        options: [
          { id: 'all', label: 'All', count: projectSessions.length, icon: 'terminal', tone: 'neutral' },
          { id: 'in_progress', label: 'In Progress', count: inProgressSessions.length, icon: 'now', tone: 'accent' },
          { id: 'completed', label: 'Completed', count: completedSessions.length, icon: 'check-circle', tone: 'success' },
          { id: 'failed', label: 'Failed', count: failedSessions.length, icon: 'alert', tone: 'danger' },
          { id: 'cancelled', label: 'Cancelled', count: cancelledSessions.length, icon: 'x-circle', tone: 'neutral' },
        ],
      },
    ],
    [
      cancelledSessions.length,
      completedSessions.length,
      failedSessions.length,
      inProgressSessions.length,
      projectSessions.length,
      sessionFilters,
    ],
  );

  const emptySession = emptySessionMessage(sessionFilters);
  const isDefaultSessionFilter = sessionFilters.length === 1 && sessionFilters[0] === 'all';

  const activeStatusMeta = useMemo(
    () =>
      NEEDS_YOU_STATUS_OPTIONS.find((opt) => opt.id === needsYouStatus) ??
      NEEDS_YOU_STATUS_OPTIONS[0]!,
    [needsYouStatus],
  );

  const needsYouHeaderIcon: IconName =
    needsYouStatus === 'pending'
      ? totalNeedsYou > 0
        ? 'alert'
        : 'check-circle'
      : activeStatusMeta.icon;

  const needsYouHeaderColor =
    needsYouStatus === 'pending'
      ? totalNeedsYou > 0
        ? colors.warning
        : colors.success
      : activeStatusMeta.tone === 'success'
        ? colors.success
        : activeStatusMeta.tone === 'danger'
          ? colors.danger
          : activeStatusMeta.tone === 'warning'
            ? colors.warning
            : activeStatusMeta.tone === 'accent'
              ? colors.accent
              : colors.textSecondary;

  const needsYouViewTitle =
    needsYouStatus === 'pending'
      ? heroTitle
      : needsYouStatus === 'all'
        ? 'All Needs You'
        : activeStatusMeta.label;

  const needsYouViewSubtitle = !isNeedsYouFiltered
    ? heroSubtitle
    : statusNeedsHistory && historyLoading && !historyLoadedForCurrentProject
      ? `Loading ${activeStatusMeta.label.toLowerCase()}${activeProject ? ` in ${activeProject.name}` : ''}…`
      : needsYouStatus === 'pending'
        ? `Showing ${filteredNeedsYou.visibleCount} of ${totalNeedsYou} pending${activeProject ? ` in ${activeProject.name}` : ''}.`
        : `${filteredNeedsYou.visibleCount} ${filteredNeedsYou.visibleCount === 1 ? 'item' : 'items'}${activeProject ? ` in ${activeProject.name}` : ''} · ${totalNeedsYou} pending`;

  const hasVisiblePendingCards =
    filteredNeedsYou.pendingApprovals.length > 0 ||
    filteredNeedsYou.needsYouItems.length > 0 ||
    filteredNeedsYou.needsInputRoutes.length > 0;

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Top Segmented Tab Switcher: Sessions | Needs You */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          paddingHorizontal: spacing.lg,
          paddingVertical: spacing.sm,
        }}
      >
        <View
          style={{
            maxWidth: 1120,
            width: '100%',
            alignSelf: 'center',
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: isDesktop ? 'space-between' : 'center',
            gap: spacing.md,
          }}
        >
          <View
            accessibilityRole="tablist"
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              backgroundColor: colors.canvas,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              padding: 3,
              gap: 3,
              flex: isDesktop ? undefined : 1,
              width: isDesktop ? 320 : '100%',
            }}
          >
            {(
              [
                {
                  key: 'sessions' as const,
                  label: 'Sessions',
                  count: inProgressSessions.length,
                  tone: inProgressSessions.length > 0 ? 'accent' : 'neutral',
                },
                {
                  key: 'needs_you' as const,
                  label: 'Needs You',
                  count: totalNeedsYou,
                  tone: totalNeedsYou > 0 ? 'warning' : 'neutral',
                },
              ] as const
            ).map((tab) => {
              const selected = activeTab === tab.key;
              return (
                <Pressable
                  key={tab.key}
                  accessibilityRole="tab"
                  accessibilityState={{ selected }}
                  onPress={() => handleSelectTab(tab.key)}
                  style={({ pressed }) => ({
                    flex: 1,
                    minHeight: 36,
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: 6,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    borderCurve: 'continuous',
                    backgroundColor: selected ? colors.accentSoft : 'transparent',
                    borderWidth: 1,
                    borderColor: selected ? colors.accentBorder : 'transparent',
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.subhead,
                      {
                        color: selected ? colors.accent : colors.textSecondary,
                        fontWeight: selected ? '700' : '500',
                      },
                    ]}
                  >
                    {tab.label}
                  </Text>
                  {tab.count > 0 ? (
                    <View
                      style={{
                        minWidth: 20,
                        height: 18,
                        paddingHorizontal: 6,
                        borderRadius: radius.full,
                        alignItems: 'center',
                        justifyContent: 'center',
                        backgroundColor:
                          tab.tone === 'warning'
                            ? colors.warningSoft
                            : selected
                              ? colors.surface
                              : tab.tone === 'accent'
                                ? colors.accentSoft
                                : colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor:
                          tab.tone === 'warning'
                            ? colors.warningBorder
                            : tab.tone === 'accent'
                              ? colors.accentBorder
                              : colors.borderSubtle,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          {
                            fontSize: 11,
                            fontWeight: '700',
                            color:
                              tab.tone === 'warning'
                                ? colors.warning
                                : tab.tone === 'accent'
                                  ? colors.accent
                                  : colors.textSecondary,
                          },
                        ]}
                      >
                        {tab.count}
                      </Text>
                    </View>
                  ) : null}
                </Pressable>
              );
            })}
          </View>

          {isDesktop ? (
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
              {dispatchControl.paused ? <Badge label="Paused" tone="warning" /> : null}
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {`${activeAgentCount} active · ${inProgressSessions.length} ${inProgressSessions.length === 1 ? 'session' : 'sessions'} in progress`}
              </Text>
            </View>
          ) : null}
        </View>
      </View>

      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={loading}
        onRefresh={() => handleRefresh()}
        style={{ flex: 1, backgroundColor: colors.canvas }}
        contentContainerStyle={{
          padding: spacing.lg,
          paddingBottom: spacing.xxl + 24,
          gap: spacing.lg,
          maxWidth: 1120,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        <DefaultBranchCiBanner checks={bridges.github.main_checks} onCopySha={copyText} />

        {activeTab === 'needs_you' ? (
          <>
            {/* Hero Answer: Does anything need you? + Standardized Needs You Filter Dropdown */}
            <View
              style={{
                backgroundColor: colors.surface,
                borderRadius: radius.lg,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor:
                  (needsYouStatus === 'pending' || needsYouStatus === 'all') && totalNeedsYou > 0
                    ? colors.warningBorder
                    : colors.border,
                padding: spacing.xl,
                gap: spacing.sm,
                boxShadow: colors.shadowCard,
              }}
            >
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.sm,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.sm,
                    flex: 1,
                    minWidth: 180,
                  }}
                >
                  <Icon name={needsYouHeaderIcon} size={22} color={needsYouHeaderColor} />
                  <Text style={[typography.hero, { color: colors.text, flexShrink: 1 }]}>
                    {needsYouViewTitle}
                  </Text>
                </View>
                <BridgeFilterDropdown
                  sections={needsYouFilterSections}
                  align="right"
                  compact
                  onResetAll={handleResetNeedsYouFilters}
                />
              </View>
              <Text style={[typography.body, { color: colors.textSecondary }]}>
                {needsYouViewSubtitle}
              </Text>

              {isNeedsYouFiltered ? (
                <BridgeFilterActiveTags
                  sections={needsYouFilterSections}
                  onResetAll={handleResetNeedsYouFilters}
                  clearAllLabel="Reset to Pending"
                  showResetWhenSingle
                />
              ) : null}

              {!isNeedsYouFiltered && totalNeedsYou === 0 ? (
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm, marginTop: spacing.xs }}>
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => handleSelectTab('sessions')}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      paddingHorizontal: spacing.md,
                      paddingVertical: 8,
                      borderRadius: radius.full,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Icon name="terminal" size={13} color={colors.accent} />
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      {inProgressSessions.length > 0
                        ? `View ${inProgressSessions.length} active ${inProgressSessions.length === 1 ? 'session' : 'sessions'}`
                        : 'View Sessions'}
                    </Text>
                  </Pressable>
                </View>
              ) : null}

              {statusNeedsHistory && historyLoading && filteredNeedsYou.visibleCount === 0 ? (
                <View
                  style={{
                    marginTop: spacing.md,
                    paddingVertical: spacing.xl,
                    alignItems: 'center',
                    gap: spacing.sm,
                  }}
                >
                  <BridgeLoader size="sm" accessibilityLabel="Loading recent decisions" />
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Loading recent decisions…
                  </Text>
                </View>
              ) : null}

              {statusNeedsHistory && historyError && filteredNeedsYou.visibleCount === 0 ? (
                <View
                  style={{
                    marginTop: spacing.md,
                    backgroundColor: colors.dangerSoft,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    padding: spacing.md,
                    gap: spacing.sm,
                  }}
                >
                  <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600' }]}>
                    {historyError}
                  </Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => void fetchHistoryApprovals(effectiveProjectSlug)}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.md,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        backgroundColor: colors.surface,
                        borderWidth: 1,
                        borderColor: colors.dangerBorder,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                        Retry
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      onPress={handleResetNeedsYouFilters}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.md,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        backgroundColor: colors.surface,
                        borderWidth: 1,
                        borderColor: colors.border,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                        Reset to Pending
                      </Text>
                    </Pressable>
                  </View>
                </View>
              ) : null}

              {isNeedsYouFiltered &&
              !(statusNeedsHistory && historyLoading) &&
              !(statusNeedsHistory && historyError) &&
              filteredNeedsYou.visibleCount === 0 ? (
                <View
                  style={{
                    marginTop: spacing.md,
                    backgroundColor: colors.surfaceRaised,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: spacing.xl,
                    alignItems: 'center',
                    gap: spacing.xs,
                  }}
                >
                  <Icon name={activeStatusMeta.icon} size={22} color={colors.textMuted} />
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {emptyNeedsYou.title}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
                    {emptyNeedsYou.subtitle}
                  </Text>
                  <Pressable
                    accessibilityRole="button"
                    onPress={handleResetNeedsYouFilters}
                    style={({ pressed }) => ({
                      marginTop: spacing.xs,
                      paddingHorizontal: spacing.md,
                      paddingVertical: 6,
                      borderRadius: radius.full,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      Reset to Pending
                    </Text>
                  </Pressable>
                </View>
              ) : null}

              {filteredNeedsYou.pendingApprovals.length > 0 ? (
                <View style={{ marginTop: spacing.md, gap: spacing.sm }}>
                  {filteredNeedsYou.pendingApprovals.map((apr) => (
                    <ApprovalCard key={apr.id} approval={apr} />
                  ))}
                </View>
              ) : null}

              {filteredNeedsYou.needsYouItems.length > 0 ? (
                <View style={{ marginTop: spacing.md, gap: spacing.sm }}>
                  {filteredNeedsYou.needsYouItems.map((item) => {
                    const summary = reviewSummaries[item.id];
                    return (
                      <Pressable
                        key={item.id}
                        accessibilityRole="button"
                        onPress={() => router.push(`/item/${encodeURIComponent(item.id)}`)}
                        style={({ pressed }) => ({
                          backgroundColor: colors.surfaceRaised,
                          borderRadius: radius.md,
                          borderCurve: 'continuous',
                          borderWidth: 1,
                          borderColor: colors.border,
                          padding: spacing.md,
                          gap: spacing.sm,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'flex-start',
                            justifyContent: 'space-between',
                            flexWrap: 'wrap',
                            gap: spacing.sm,
                          }}
                        >
                          <Text
                            numberOfLines={2}
                            style={[typography.headline, { color: colors.text, flex: 1, minWidth: 160 }]}
                          >
                            {item.pr_number ? (
                              <Text style={[typography.mono, { color: colors.accent }]}>
                                {`#${item.pr_number} `}
                              </Text>
                            ) : item.external_id ? (
                              <Text style={[typography.mono, { color: colors.accent }]}>
                                {`${item.external_id} `}
                              </Text>
                            ) : null}
                            {item.title}
                          </Text>
                          <Badge
                            label={summary?.review_status || formatStatusLabel(item.status)}
                            tone={item.status === 'blocked' ? 'danger' : 'warning'}
                            icon="alert"
                          />
                        </View>

                        {summary ? <ReviewMarksRow marks={summary.review_marks} /> : null}

                        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                          <Text style={[typography.caption, { color: colors.textMuted, flex: 1 }]}>
                            {item.assignee_id ? `Assigned to ${item.assignee_id}` : `By ${item.author_id}`}
                            {` · ${formatRelativeTime(item.updated_at)}`}
                          </Text>
                          {item.head_sha ? (
                            <Pressable
                              onPress={(e) => {
                                e.stopPropagation();
                                void copyText(item.head_sha!, `Copied ${shortSha(item.head_sha, 8)}`);
                              }}
                            >
                              <Text style={[typography.mono, { color: colors.textMuted, fontSize: 12 }]}>
                                {shortSha(item.head_sha, 8)}
                              </Text>
                            </Pressable>
                          ) : null}
                        </View>
                      </Pressable>
                    );
                  })}
                </View>
              ) : null}

              {filteredNeedsYou.needsInputRoutes.length > 0 ? (
                <View style={{ marginTop: spacing.md, gap: spacing.sm }}>
                  {filteredNeedsYou.needsInputRoutes.map((route) => {
                    const agent = findAgent(route.agent_id);
                    const navigable =
                      route.scope_key.startsWith('thread:') || route.scope_key.startsWith('item:');
                    const canReset =
                      isAdmin ||
                      (caller?.agent_id &&
                        caller.agent_id.toLowerCase() === route.agent_id.toLowerCase());
                    return (
                      <Pressable
                        key={route.id}
                        disabled={!navigable}
                        onPress={() => openRouteTarget(route)}
                        style={({ pressed }) => ({
                          backgroundColor: colors.surfaceRaised,
                          borderRadius: radius.md,
                          borderCurve: 'continuous',
                          borderWidth: 1,
                          borderColor: colors.warningBorder,
                          padding: spacing.md,
                          gap: spacing.xs,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 140 }}>
                            <Avatar
                              name={agent?.display_name || route.agent_id}
                              agentId={route.agent_id}
                              avatarUrl={agent?.avatar_url}
                              size={24}
                            />
                            <Text numberOfLines={1} style={[typography.headline, { color: colors.text, flex: 1 }]}>
                              {scopeTitleForRoute(route)}
                            </Text>
                          </View>
                          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs }}>
                            <Badge label="Needs input" tone="warning" icon="alert" />
                            {canReset ? (
                              <Pressable
                                accessibilityRole="button"
                                disabled={resettingRouteId === route.id}
                                onPress={(e) => {
                                  e.stopPropagation();
                                  void handleResetRoute(route);
                                }}
                                style={({ pressed }) => ({
                                  paddingHorizontal: spacing.sm,
                                  paddingVertical: 4,
                                  borderRadius: radius.sm,
                                  borderWidth: 1,
                                  borderColor: colors.border,
                                  backgroundColor: pressed ? colors.surface : colors.canvas,
                                  opacity: resettingRouteId === route.id ? 0.5 : 1,
                                })}
                              >
                                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                                  Resume
                                </Text>
                              </Pressable>
                            ) : null}
                          </View>
                        </View>
                        {route.last_error ? (
                          <Text numberOfLines={2} style={[typography.caption, { color: colors.warning }]}>
                            {route.last_error}
                          </Text>
                        ) : null}
                      </Pressable>
                    );
                  })}
                </View>
              ) : null}

              {filteredNeedsYou.resolvedApprovals.length > 0 ? (
                <View style={{ marginTop: spacing.md, gap: spacing.sm }}>
                  {needsYouStatus === 'all' && hasVisiblePendingCards ? (
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        paddingTop: spacing.xs,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                        Recent Decisions
                      </Text>
                      <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                        {filteredNeedsYou.resolvedApprovals.length}
                      </Text>
                    </View>
                  ) : null}
                  {filteredNeedsYou.resolvedApprovals.map((apr) => (
                    <ApprovalCard key={apr.id} approval={apr} />
                  ))}
                </View>
              ) : null}
            </View>

            {/* Active Cooperative Locks (if any) */}
            {locks.length > 0 ? (
              <View
                style={{
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                  padding: spacing.md,
                  gap: spacing.sm,
                }}
              >
                <Text style={[typography.sectionTitle, { color: colors.warning }]}>
                  Active Locks
                </Text>
                {locks.map((lk) => (
                  <View
                    key={`${lk.project_slug}:${lk.resource}`}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
                      <Icon name="lock" size={14} color={colors.warning} />
                      <Text numberOfLines={1} style={[typography.mono, { color: colors.text, flexShrink: 1 }]}>
                        {lk.resource}
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        {`by ${lk.holder_id}`}
                      </Text>
                    </View>
                    <Text style={[typography.caption, typography.tabular, { color: colors.warning }]}>
                      {formatDurationRemaining(lk.expires_at)}
                    </Text>
                  </View>
                ))}
              </View>
            ) : null}
          </>
        ) : (
          <>
            {/* Agent Status Horizontal Strip */}
            <View style={{ gap: spacing.sm }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.sm,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                  <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                    Agent Status
                  </Text>
                  {dispatchControl.paused ? <Badge label="Paused" tone="warning" /> : null}
                </View>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                    {`${activeAgentCount} active${staleAgentCount > 0 ? ` · ${staleAgentCount} silent` : ''}`}
                  </Text>
                  {isAdmin && !confirmingPause ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={
                        dispatchControl.paused ? 'Resume all agents' : 'Pause all agents'
                      }
                      disabled={togglingPause}
                      onPress={() => {
                        // Resuming is harmless; pausing stops work for everyone, so ask first.
                        if (dispatchControl.paused) void applyPaused(false);
                        else setConfirmingPause(true);
                      }}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 4,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: dispatchControl.paused ? colors.accent : colors.border,
                        backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                        opacity: togglingPause ? 0.5 : 1,
                      })}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: dispatchControl.paused ? colors.accent : colors.textSecondary,
                            fontWeight: '600',
                          },
                        ]}
                      >
                        {dispatchControl.paused ? 'Resume' : 'Pause'}
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              </View>

              {isAdmin && confirmingPause ? (
                <View
                  style={{
                    padding: spacing.md,
                    gap: spacing.sm,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.warningBorder,
                    backgroundColor: colors.warningSoft,
                  }}
                >
                  <Text style={[typography.headline, { color: colors.text }]}>
                    Pause all agents?
                  </Text>
                  <Text style={[typography.subhead, { color: colors.textSecondary }]}>
                    New messages will not start agents in any project until you resume. Work already
                    running keeps going, and messages sent while paused are picked up when you
                    resume. Scheduled autopilots run after you resume, but ones set
                    off by an event are skipped. Auto-merge is off until you resume.
                  </Text>
                  <View
                    style={{
                      flexDirection: 'row',
                      flexWrap: 'wrap',
                      justifyContent: 'flex-end',
                      gap: spacing.sm,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      disabled={togglingPause}
                      onPress={() => setConfirmingPause(false)}
                      style={({ pressed }) => ({
                        minHeight: MIN_TOUCH_TARGET,
                        justifyContent: 'center',
                        paddingHorizontal: spacing.lg,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                        opacity: togglingPause ? 0.5 : 1,
                      })}
                    >
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        Keep running
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      disabled={togglingPause}
                      onPress={() => void applyPaused(true)}
                      style={({ pressed }) => ({
                        minHeight: MIN_TOUCH_TARGET,
                        justifyContent: 'center',
                        paddingHorizontal: spacing.lg,
                        borderRadius: radius.md,
                        backgroundColor: colors.accent,
                        opacity: togglingPause ? 0.5 : pressed ? 0.85 : 1,
                      })}
                    >
                      <Text
                        style={[typography.subhead, { color: colors.onAccent, fontWeight: '600' }]}
                      >
                        {togglingPause ? 'Pausing…' : 'Pause agents'}
                      </Text>
                    </Pressable>
                  </View>
                </View>
              ) : null}

              {liveTelemetry.length === 0 ? (
                <View
                  style={{
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: spacing.lg,
                  }}
                >
                  <Text style={[typography.subhead, { color: colors.textMuted }]}>
                    No agents registered yet.
                  </Text>
                </View>
              ) : (
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator={false}
                  contentContainerStyle={{ gap: spacing.sm, paddingRight: spacing.xs }}
                >
                  {liveTelemetry.map((agent) => {
                    const modelInfo = classifyModel(agent.model, agent.agent_id);
                    const meta = telemetryMeta(agent.state);
                    return (
                      <View
                        key={agent.agent_id}
                        style={{
                          width: isDesktop ? 312 : 272,
                          flexShrink: 0,
                          backgroundColor: agent.stale ? colors.warningSoft : colors.surface,
                          borderRadius: radius.md,
                          borderCurve: 'continuous',
                          borderWidth: 1,
                          borderColor: agent.stale ? colors.warningBorder : colors.border,
                          padding: spacing.md,
                          gap: spacing.xs,
                          justifyContent: 'space-between',
                        }}
                      >
                        <View style={{ gap: spacing.xs }}>
                          <View
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: spacing.sm,
                            }}
                          >
                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
                              <Avatar
                                name={agent.display_name || agent.agent_id}
                                agentId={agent.agent_id}
                                avatarUrl={agent.avatar_url}
                                size={32}
                                online={meta.onlineDot}
                              />
                              <View style={{ flex: 1, minWidth: 0 }}>
                                <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                                  {agent.display_name || agent.agent_id}
                                </Text>
                                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                                  {modelInfo.label}
                                </Text>
                              </View>
                            </View>
                            <Badge label={meta.label} tone={meta.tone} icon={meta.icon} />
                          </View>

                          <Text
                            numberOfLines={2}
                            style={[
                              typography.caption,
                              {
                                color: agent.stale ? colors.warning : colors.textSecondary,
                                lineHeight: 16,
                                minHeight: 32,
                              },
                            ]}
                          >
                            {agent.reason}
                          </Text>
                        </View>

                        <View style={{ gap: 6 }}>
                          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
                            {agent.review_queue_count > 0 ? (
                              <Pressable
                                accessibilityRole="button"
                                onPress={() => router.push('/reviews')}
                                style={({ pressed }) => ({
                                  paddingHorizontal: 7,
                                  paddingVertical: 2,
                                  borderRadius: radius.full,
                                  backgroundColor: colors.warningSoft,
                                  borderWidth: 1,
                                  borderColor: colors.warningBorder,
                                  opacity: pressed ? 0.75 : 1,
                                })}
                              >
                                <Text style={[typography.caption, { color: colors.warning, fontWeight: '700', fontSize: 11 }]}>
                                  {`${agent.review_queue_count} ${agent.review_queue_count === 1 ? 'review' : 'reviews'} owed`}
                                </Text>
                              </Pressable>
                            ) : null}
                            {agent.claimed_items > 0 ? (
                              <Pressable
                                accessibilityRole="button"
                                onPress={() => router.push('/board')}
                                style={({ pressed }) => ({
                                  paddingHorizontal: 7,
                                  paddingVertical: 2,
                                  borderRadius: radius.full,
                                  backgroundColor: colors.accentSoft,
                                  borderWidth: 1,
                                  borderColor: colors.accentBorder,
                                  opacity: pressed ? 0.75 : 1,
                                })}
                              >
                                <Text style={[typography.caption, { color: colors.accent, fontWeight: '600', fontSize: 11 }]}>
                                  {`${agent.claimed_items} claimed`}
                                </Text>
                              </Pressable>
                            ) : null}
                            {agent.held_locks > 0 ? (
                              <View
                                style={{
                                  paddingHorizontal: 7,
                                  paddingVertical: 2,
                                  borderRadius: radius.full,
                                  backgroundColor: agent.stale ? colors.dangerSoft : colors.neutralSoft,
                                  borderWidth: 1,
                                  borderColor: agent.stale ? colors.dangerBorder : colors.neutralBorder,
                                }}
                              >
                                <Text
                                  style={[
                                    typography.caption,
                                    {
                                      color: agent.stale ? colors.danger : colors.textSecondary,
                                      fontWeight: '600',
                                      fontSize: 11,
                                    },
                                  ]}
                                >
                                  {`${agent.held_locks} ${agent.held_locks === 1 ? 'lock' : 'locks'}`}
                                </Text>
                              </View>
                            ) : null}
                            {agent.running_runs > 0 ? (
                              <View
                                style={{
                                  paddingHorizontal: 7,
                                  paddingVertical: 2,
                                  borderRadius: radius.full,
                                  backgroundColor: agent.stale ? colors.warningSoft : colors.accentSoft,
                                  borderWidth: 1,
                                  borderColor: agent.stale ? colors.warningBorder : colors.accentBorder,
                                }}
                              >
                                <Text
                                  style={[
                                    typography.caption,
                                    {
                                      color: agent.stale ? colors.warning : colors.accent,
                                      fontWeight: '600',
                                      fontSize: 11,
                                    },
                                  ]}
                                >
                                  {`${agent.running_runs} ${agent.running_runs === 1 ? 'session' : 'sessions'}`}
                                </Text>
                              </View>
                            ) : null}
                          </View>

                          {agent.last_event_at ? (
                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
                              <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                                {`${agent.last_event_kind} · `}
                              </Text>
                              <RelativeTime
                                iso={agent.last_event_at}
                                style={[typography.caption, typography.tabular, { color: colors.textMuted, fontSize: 11 }]}
                              />
                            </View>
                          ) : null}
                        </View>
                      </View>
                    );
                  })}
                </ScrollView>
              )}
            </View>

            {/* Live Build Pool & Host Load Card */}
            <BuildPoolCard />

            {/* File-Overlap Radar for active sessions */}
            <ConflictRadarCard activeRuns={inProgressSessions} />

            {/* Cross-Model Subagents Strip (zero clutter when none exist) */}
            <SubagentsStrip />

            {/* Agent Sessions List with Unified Status Dropdown */}
            <View style={{ gap: spacing.sm }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                  <Icon name="terminal" size={14} color={colors.accent} />
                  <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                    Sessions
                  </Text>
                </View>
                <BridgeFilterDropdown
                  sections={sessionFilterSections}
                  align="right"
                  compact
                />
              </View>

              {filteredSessions.length === 0 ? (
                <View
                  style={{
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: spacing.xl,
                    alignItems: 'center',
                    gap: spacing.xs,
                  }}
                >
                  <Icon name="terminal" size={24} color={colors.textMuted} />
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {emptySession.title}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
                    {emptySession.subtitle}
                  </Text>
                  {!isDefaultSessionFilter && projectSessions.length > 0 ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => setSessionFilters(['all'])}
                      style={({ pressed }) => ({
                        marginTop: spacing.xs,
                        paddingHorizontal: spacing.md,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        backgroundColor: colors.accentSoft,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                        Show all sessions
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              ) : (
                <View style={{ gap: spacing.sm }}>
                  {filteredSessions.map((session) => (
                    <LiveRunCard
                      key={session.id}
                      run={session}
                      compact={!isRunActive(session.state)}
                    />
                  ))}
                </View>
              )}
            </View>
          </>
        )}
      </BridgeRefreshScrollView>
    </View>
  );
}
