import { useFocusEffect, useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { ActiveRunPill } from '@/components/active-run-pill';
import { Badge } from '@/components/badge';
import type { BridgeFilterSection } from '@/components/bridge-filter-dropdown';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { GoalEditorModal } from '@/components/goal-editor-modal';
import { GoalSettingsModal } from '@/components/goal-settings-modal';
import { GoalsTrendChart } from '@/components/goals-trend-chart';
import { Icon } from '@/components/icon';
import { ListFilterHeader } from '@/components/list-filter-header';
import { ModalHeader } from '@/components/modal-header';
import {
  extractGoalDraftAgents,
  extractGoalDraftExcerpt,
  formatGoalDraftTitle,
  isGoalDraftSessionThread,
} from '@/lib/agent-prompt-creators';
import { ApiError } from '@/lib/api';
import {
  formatGoalActiveWorkSummary,
  formatGoalHeadlineValue,
  formatGoalProgressNote,
  formatGoalTargetText,
  formatMetricValue,
  goalCadenceLabel,
  goalEvidenceSourceLabel,
  goalStatusLabel,
  goalStatusTone,
  resolveGoalActiveWork,
  resolveGoalRunTargetLabel,
  shortSha,
} from '@/lib/goals';
import { formatRelativeTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  Goal,
  GoalEvidence,
  GoalEvidenceSource,
  GoalLink,
  GoalLinkKind,
  GoalStatus,
  UpdateGoalAutonomyInput,
  UpdateGoalInput,
} from '@/types/bridge';

type EvidenceFilter = 'all' | GoalEvidenceSource;

export function GoalsView({
  projectSlug,
  canWrite,
  resetNonce = 0,
}: {
  projectSlug: string;
  canWrite: boolean;
  resetNonce?: number;
}) {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const {
    api,
    agents,
    activeRuns,
    caller,
    items,
    milestones,
    projects,
    threads,
    projectDispatchSettings,
    goalsRevision,
    deleteThread,
    openRunInspector,
    showToast,
  } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';
  const agentLabelById = useMemo(() => {
    const map = new Map<string, string>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a.display_name || a.agent_id);
    }
    return map;
  }, [agents]);
  const projectName = useMemo(
    () => projects.find((p) => p.slug === projectSlug)?.name ?? projectSlug,
    [projectSlug, projects],
  );

  const [goals, setGoals] = useState<Goal[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [statusFilter, setStatusFilter] = useState<string[]>(['all']);

  // Dedicated detail page state: non-null hides KPI strip & list completely.
  const [selectedGoalId, setSelectedGoalId] = useState<string | null>(null);
  const [selectedGoal, setSelectedGoal] = useState<Goal | null>(null);
  const [evidence, setEvidence] = useState<GoalEvidence[]>([]);
  const [timelineEvidence, setTimelineEvidence] = useState<GoalEvidence[] | null>(null);
  const [timelineLoading, setTimelineLoading] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [evidenceFilter, setEvidenceFilter] = useState<EvidenceFilter>('all');
  const [mutating, setMutating] = useState(false);
  const [runningCheckin, setRunningCheckin] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [confirmPauseId, setConfirmPauseId] = useState<string | null>(null);
  // Screen offset of the settings dropdown; null while it is closed.
  const [settingsTop, setSettingsTop] = useState<number | null>(null);
  const gearRef = useRef<React.ComponentRef<typeof View>>(null);

  const [createOpen, setCreateOpen] = useState(false);
  const [confirmDiscardDraftId, setConfirmDiscardDraftId] = useState<string | null>(null);
  const [discardingDraftId, setDiscardingDraftId] = useState<string | null>(null);
  const [linkPickerOpen, setLinkPickerOpen] = useState(false);
  const [linkKind, setLinkKind] = useState<GoalLinkKind>('item');

  const listReqRef = useRef(0);
  const detailReqRef = useRef(0);
  const evidenceReqRef = useRef(0);
  const activeProjectRef = useRef(projectSlug);
  const activeGoalIdRef = useRef<string | null>(selectedGoalId);
  const activeEvidenceFilterRef = useRef<EvidenceFilter>(evidenceFilter);
  const selectedGoalRef = useRef<Goal | null>(selectedGoal);

  useEffect(() => {
    activeEvidenceFilterRef.current = evidenceFilter;
  }, [evidenceFilter]);

  useEffect(() => {
    selectedGoalRef.current = selectedGoal;
  }, [selectedGoal]);

  const fetchGoals = useCallback(
    async (opts?: { silent?: boolean }) => {
      const reqId = ++listReqRef.current;
      const reqProject = projectSlug;
      if (!reqProject) {
        setGoals([]);
        setLoading(false);
        setRefreshing(false);
        return;
      }
      if (!opts?.silent) setLoading(true);
      setLoadError(null);
      try {
        const list = await api.listGoals(reqProject);
        if (reqId !== listReqRef.current || activeProjectRef.current !== reqProject) return;
        setGoals(list);
      } catch (err) {
        if (reqId !== listReqRef.current || activeProjectRef.current !== reqProject) return;
        if (err instanceof ApiError && err.status === 404) {
          setLoadError('The connected hub does not include the Goals API yet. Deploy main to enable Goals.');
        } else {
          setLoadError(err instanceof Error ? err.message : 'Failed to load goals');
        }
      } finally {
        if (reqId === listReqRef.current) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [api, projectSlug],
  );

  const fetchFilteredEvidence = useCallback(
    async (goalId: string, filter: EvidenceFilter) => {
      const reqId = ++evidenceReqRef.current;
      if (filter === 'all') {
        setTimelineEvidence(null);
        setTimelineLoading(false);
        return;
      }
      const reqProject = activeProjectRef.current;
      setTimelineEvidence(null);
      setTimelineLoading(true);
      try {
        const filtered = await api.listGoalEvidence(goalId, { source: filter, limit: 150 });
        if (
          reqId !== evidenceReqRef.current ||
          activeGoalIdRef.current !== goalId ||
          activeProjectRef.current !== reqProject ||
          activeEvidenceFilterRef.current !== filter
        ) {
          return;
        }
        setTimelineEvidence(filtered);
      } catch (err) {
        if (
          reqId === evidenceReqRef.current &&
          activeGoalIdRef.current === goalId &&
          activeProjectRef.current === reqProject
        ) {
          showToast(err instanceof Error ? err.message : 'Failed to filter evidence', 'danger');
        }
      } finally {
        if (reqId === evidenceReqRef.current) {
          setTimelineLoading(false);
        }
      }
    },
    [api, showToast],
  );

  const fetchDetail = useCallback(
    async (goalId: string, opts?: { isRefresh?: boolean }) => {
      const reqId = ++detailReqRef.current;
      const reqProject = activeProjectRef.current;
      const reqFilter = activeEvidenceFilterRef.current;
      if (!opts?.isRefresh) setDetailLoading(true);
      try {
        const [goal, ev, filteredEv] = await Promise.all([
          api.getGoal(goalId),
          api.listGoalEvidence(goalId, { limit: 150 }),
          reqFilter === 'all'
            ? Promise.resolve<GoalEvidence[] | null>(null)
            : api.listGoalEvidence(goalId, { source: reqFilter, limit: 150 }),
        ]);
        if (
          reqId !== detailReqRef.current ||
          activeGoalIdRef.current !== goalId ||
          activeProjectRef.current !== reqProject ||
          goal.project_slug !== reqProject
        ) {
          return;
        }
        setSelectedGoal(goal);
        selectedGoalRef.current = goal;
        setEvidence(ev);
        if (filteredEv !== null && activeEvidenceFilterRef.current === reqFilter) {
          setTimelineEvidence(filteredEv);
        }
        setGoals((prev) => {
          const exists = prev.some((g) => g.id === goal.id);
          return exists ? prev.map((g) => (g.id === goal.id ? goal : g)) : [goal, ...prev];
        });
      } catch (err) {
        if (
          reqId !== detailReqRef.current ||
          activeGoalIdRef.current !== goalId ||
          activeProjectRef.current !== reqProject
        ) {
          return;
        }
        showToast(err instanceof Error ? err.message : 'Failed to load goal details', 'danger');
        const isNotFound = err instanceof ApiError && err.status === 404;
        const hasLoaded = selectedGoalRef.current?.id === goalId;
        if (isNotFound || (!opts?.isRefresh && !hasLoaded)) {
          setSelectedGoalId(null);
          setSelectedGoal(null);
          selectedGoalRef.current = null;
        }
      } finally {
        if (reqId === detailReqRef.current) {
          setDetailLoading(false);
        }
      }
    },
    [api, showToast],
  );

  useEffect(() => {
    activeProjectRef.current = projectSlug;
    activeGoalIdRef.current = null;
    listReqRef.current += 1;
    detailReqRef.current += 1;
    evidenceReqRef.current += 1;
    setGoals([]);
    setSelectedGoalId(null);
    setSelectedGoal(null);
    selectedGoalRef.current = null;
    setEvidence([]);
    setTimelineEvidence(null);
    setTimelineLoading(false);
    setEvidenceFilter('all');
    activeEvidenceFilterRef.current = 'all';
    setConfirmDelete(false);
    setRefreshing(false);
    void fetchGoals();
  }, [projectSlug, fetchGoals]);

  useEffect(() => {
    if (resetNonce > 0) {
      setSelectedGoalId(null);
    }
  }, [resetNonce]);

  // Refresh live when goals or goal evidence change over SSE (e.g. an agent calls bridge_goal_upsert).
  const lastSeenGoalsRevisionRef = useRef(goalsRevision);
  useEffect(() => {
    if (goalsRevision === lastSeenGoalsRevisionRef.current) return;
    lastSeenGoalsRevisionRef.current = goalsRevision;
    const openId = activeGoalIdRef.current;
    if (openId) {
      void fetchDetail(openId, { isRefresh: true });
    } else {
      void fetchGoals({ silent: true });
    }
  }, [fetchDetail, fetchGoals, goalsRevision]);

  // Refresh silently when returning from a goal-crafting thread so newly created goals appear immediately.
  const hasFocusedOnceRef = useRef(false);
  useFocusEffect(
    useCallback(() => {
      if (!hasFocusedOnceRef.current) {
        hasFocusedOnceRef.current = true;
        return;
      }
      const openId = activeGoalIdRef.current;
      if (openId) {
        void fetchDetail(openId, { isRefresh: true });
      } else {
        void fetchGoals({ silent: true });
      }
    }, [fetchDetail, fetchGoals]),
  );

  useEffect(() => {
    activeGoalIdRef.current = selectedGoalId;
    detailReqRef.current += 1;
    evidenceReqRef.current += 1;
    setRefreshing(false);
    setSettingsTop(null);
    setConfirmPauseId(null);
    if (!selectedGoalId) {
      setSelectedGoal(null);
      selectedGoalRef.current = null;
      setEvidence([]);
      setTimelineEvidence(null);
      setTimelineLoading(false);
      setConfirmDelete(false);
      return;
    }
    setSelectedGoal((prev) => (prev && prev.id === selectedGoalId ? prev : null));
    setEvidence([]);
    setTimelineEvidence(null);
    setTimelineLoading(false);
    setEvidenceFilter('all');
    activeEvidenceFilterRef.current = 'all';
    setConfirmDelete(false);
    void fetchDetail(selectedGoalId);
  }, [selectedGoalId, fetchDetail]);

  // Someone else may pause while the question is open; asking again later must start fresh.
  const selectedStatus = selectedGoal?.status;
  useEffect(() => {
    if (selectedStatus && selectedStatus !== 'active') setConfirmPauseId(null);
  }, [selectedStatus]);

  const handleSelectEvidenceFilter = useCallback(
    (next: EvidenceFilter) => {
      setEvidenceFilter(next);
      activeEvidenceFilterRef.current = next;
      if (activeGoalIdRef.current) {
        void fetchFilteredEvidence(activeGoalIdRef.current, next);
      }
    },
    [fetchFilteredEvidence],
  );

  const handleRefresh = useCallback(() => {
    setRefreshing(true);
    const goalId = activeGoalIdRef.current;
    if (goalId) {
      const reqId = detailReqRef.current + 1;
      void fetchDetail(goalId, { isRefresh: true }).finally(() => {
        if (detailReqRef.current === reqId) setRefreshing(false);
      });
    } else {
      void fetchGoals({ silent: true });
    }
  }, [fetchDetail, fetchGoals]);

  const projectMilestones = useMemo(
    () => milestones.filter((m) => m.project_slug === projectSlug),
    [milestones, projectSlug],
  );
  const projectItems = useMemo(
    () => items.filter((i) => i.project_slug === projectSlug),
    [items, projectSlug],
  );
  const projectThreads = useMemo(
    () => threads.filter((t) => t.project_slug === projectSlug),
    [threads, projectSlug],
  );
  const linkableProjectThreads = useMemo(
    () => projectThreads.filter((t) => !t.archived_at && !isGoalDraftSessionThread(t)),
    [projectThreads],
  );
  const linkedGoalThreadIds = useMemo(() => {
    const ids = new Set<string>();
    for (const g of goals) {
      if (g.thread_id) ids.add(g.thread_id);
    }
    return ids;
  }, [goals]);
  const draftSessions = useMemo(
    () =>
      projectThreads
        .filter(
          (t) =>
            !t.archived_at &&
            isGoalDraftSessionThread(t) &&
            !linkedGoalThreadIds.has(t.id),
        )
        .sort((a, b) =>
          (b.last_activity_at || b.created_at).localeCompare(a.last_activity_at || a.created_at),
        ),
    [linkedGoalThreadIds, projectThreads],
  );

  const queryMatchedGoals = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return goals;
    return goals.filter((g) =>
      [g.title, g.statement ?? '', g.metric_name ?? '', g.status]
        .join(' ')
        .toLowerCase()
        .includes(q),
    );
  }, [goals, query]);

  const queryMatchedDraftSessions = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return draftSessions;
    return draftSessions.filter((t) =>
      [
        formatGoalDraftTitle(t.title),
        extractGoalDraftExcerpt(t.body),
        extractGoalDraftAgents(t.body).join(' '),
        'draft',
      ]
        .join(' ')
        .toLowerCase()
        .includes(q),
    );
  }, [draftSessions, query]);

  const filteredGoals = useMemo(() => {
    if (statusFilter.includes('all') || statusFilter.length === 0) return queryMatchedGoals;
    return queryMatchedGoals.filter((g) => statusFilter.includes(g.status));
  }, [queryMatchedGoals, statusFilter]);

  const filteredDraftSessions = useMemo(() => {
    if (
      statusFilter.includes('all') ||
      statusFilter.length === 0 ||
      statusFilter.includes('draft')
    ) {
      return queryMatchedDraftSessions;
    }
    return [];
  }, [queryMatchedDraftSessions, statusFilter]);

  const displayedEvidence = evidenceFilter === 'all' ? evidence : (timelineEvidence ?? []);

  const kpis = useMemo(() => {
    const active = goals.filter((g) => g.status === 'active').length;
    const drafts = goals.filter((g) => g.status === 'draft').length + draftSessions.length;
    const paused = goals.filter((g) => g.status === 'paused').length;
    const stalled = goals.filter((g) => g.status === 'stalled').length;
    const met = goals.filter((g) => g.status === 'met').length;
    const archived = goals.filter((g) => g.status === 'archived').length;
    const totalBudget = goals
      .filter((g) => g.status === 'active')
      .reduce((sum, g) => sum + g.daily_turn_budget, 0);
    return { active, drafts, paused, stalled, met, archived, totalBudget };
  }, [draftSessions.length, goals]);

  const queryCounts = useMemo(() => {
    let active = 0;
    let drafts = queryMatchedDraftSessions.length;
    let paused = 0;
    let stalled = 0;
    let met = 0;
    let archived = 0;
    for (const g of queryMatchedGoals) {
      if (g.status === 'active') active += 1;
      else if (g.status === 'draft') drafts += 1;
      else if (g.status === 'paused') paused += 1;
      else if (g.status === 'stalled') stalled += 1;
      else if (g.status === 'met') met += 1;
      else if (g.status === 'archived') archived += 1;
    }
    return {
      all: queryMatchedGoals.length + queryMatchedDraftSessions.length,
      active,
      drafts,
      paused,
      stalled,
      met,
      archived,
    };
  }, [queryMatchedDraftSessions.length, queryMatchedGoals]);

  const goalFilterSections = useMemo<BridgeFilterSection[]>(
    () => [
      {
        id: 'status',
        label: 'Status',
        multi: true,
        selected: statusFilter,
        defaultValue: ['all'],
        catchAllIds: ['all'],
        onChange: setStatusFilter,
        options: [
          { id: 'all', label: 'All', count: queryCounts.all, icon: 'layers', tone: 'neutral' },
          { id: 'active', label: 'Active', count: queryCounts.active, icon: 'now', tone: 'accent' },
          { id: 'draft', label: 'Draft', count: queryCounts.drafts, icon: 'edit', tone: 'neutral' },
          { id: 'paused', label: 'Paused', count: queryCounts.paused, icon: 'pause', tone: 'warning' },
          { id: 'stalled', label: 'Stalled', count: queryCounts.stalled, icon: 'alert', tone: 'danger' },
          { id: 'met', label: 'Met', count: queryCounts.met, icon: 'check-circle', tone: 'success' },
          { id: 'archived', label: 'Archived', count: queryCounts.archived, icon: 'archive', tone: 'neutral' },
        ],
      },
    ],
    [queryCounts, statusFilter],
  );

  const hasActiveGoalFilter =
    Boolean(query.trim()) || !(statusFilter.length === 1 && statusFilter[0] === 'all');

  const handleDiscardDraftSession = useCallback(
    async (threadId: string) => {
      if (discardingDraftId) return;
      setDiscardingDraftId(threadId);
      try {
        await deleteThread(threadId);
        setConfirmDiscardDraftId((cur) => (cur === threadId ? null : cur));
        showToast('Discarded goal draft', 'info');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to discard goal draft', 'danger');
      } finally {
        setDiscardingDraftId(null);
      }
    },
    [deleteThread, discardingDraftId, showToast],
  );

  const resolveLinkLabel = useCallback(
    (link: GoalLink): { label: string; kindLabel: string; route?: string } => {
      if (link.target_kind === 'milestone') {
        const ms = projectMilestones.find((m) => m.id === link.target_id);
        return { label: ms?.title ?? link.target_id.slice(0, 8), kindLabel: 'Milestone' };
      }
      if (link.target_kind === 'thread') {
        const th = projectThreads.find((t) => t.id === link.target_id);
        return {
          label: th?.title ?? link.target_id.slice(0, 8),
          kindLabel: 'Thread',
          route: `/thread/${encodeURIComponent(link.target_id)}`,
        };
      }
      const it = projectItems.find((i) => i.id === link.target_id);
      return {
        label: it
          ? it.pr_number
            ? `PR #${it.pr_number} · ${it.title}`
            : it.title
          : link.target_id.slice(0, 8),
        kindLabel: it?.pr_number ? 'PR' : 'Task',
        route: `/item/${encodeURIComponent(link.target_id)}`,
      };
    },
    [projectItems, projectMilestones, projectThreads],
  );

  const handleStatusChange = async (goal: Goal, nextStatus: GoalStatus) => {
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    setMutating(true);
    try {
      const updated = await api.updateGoal(reqGoalId, { status: nextStatus });
      if (activeProjectRef.current !== reqProject) return;
      setGoals((prev) => prev.map((g) => (g.id === updated.id ? updated : g)));
      if (activeGoalIdRef.current === reqGoalId) {
        setSelectedGoal(updated);
        selectedGoalRef.current = updated;
      }
      setConfirmPauseId(null);
      showToast(
        goal.status === 'draft' && nextStatus === 'active'
          ? 'Goal activated — starting first check-in'
          : `Goal marked ${goalStatusLabel(nextStatus)}`,
        'success',
      );
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Status update failed', 'danger');
      }
    } finally {
      setMutating(false);
    }
  };

  const handleOpenSettings = () => {
    const fallbackTop = 106;
    if (typeof gearRef.current?.measureInWindow === 'function') {
      gearRef.current.measureInWindow((_x, y, _w, h) => {
        setSettingsTop(Number.isFinite(y) && h > 0 ? y + h + 6 : fallbackTop);
      });
    } else {
      setSettingsTop(fallbackTop);
    }
  };

  const handleSaveGoalSettings = async (goal: Goal, patch: UpdateGoalInput) => {
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    setMutating(true);
    try {
      const updated = await api.updateGoal(reqGoalId, patch);
      if (activeProjectRef.current !== reqProject) return;
      setGoals((prev) => prev.map((g) => (g.id === updated.id ? updated : g)));
      if (activeGoalIdRef.current === reqGoalId) {
        setSelectedGoal(updated);
        selectedGoalRef.current = updated;
      }
      setSettingsTop(null);
      showToast('Goal settings saved', 'success');
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Settings update failed', 'danger');
      }
    } finally {
      setMutating(false);
    }
  };

  const handleRunCheckin = async (goal: Goal) => {
    if (!isAdmin || runningCheckin || mutating) return;
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    setRunningCheckin(true);
    try {
      const res = await api.runGoalCheckin(reqGoalId);
      if (activeProjectRef.current !== reqProject) return;
      setGoals((prev) => prev.map((g) => (g.id === res.goal.id ? res.goal : g)));
      if (activeGoalIdRef.current === reqGoalId) {
        setSelectedGoal(res.goal);
        selectedGoalRef.current = res.goal;
        void fetchDetail(reqGoalId, { isRefresh: true });
      }
      showToast(
        res.checkin.status === 'awaiting_measurement'
          ? `Started check-in round #${res.checkin.round_number}`
          : `Check-in round #${res.checkin.round_number} posted`,
        'success',
      );
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Failed to run check-in', 'danger');
      }
    } finally {
      setRunningCheckin(false);
    }
  };

  const handleAutonomyChange = async (goal: Goal, patch: UpdateGoalAutonomyInput) => {
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    setMutating(true);
    try {
      const updated = await api.setGoalAutonomy(reqGoalId, patch);
      if (activeProjectRef.current !== reqProject) return;
      setGoals((prev) => prev.map((g) => (g.id === updated.id ? updated : g)));
      if (activeGoalIdRef.current === reqGoalId) {
        setSelectedGoal(updated);
        selectedGoalRef.current = updated;
      }
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Settings update failed', 'danger');
      }
    } finally {
      setMutating(false);
    }
  };

  const handleToggleChecklist = async (goal: Goal, itemId: string) => {
    if (!isAdmin) return;
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    const reqFilter = activeEvidenceFilterRef.current;
    setMutating(true);
    try {
      const fresh = await api.getGoal(reqGoalId);
      if (activeProjectRef.current !== reqProject || activeGoalIdRef.current !== reqGoalId) return;
      const target = fresh.checklist.find((item) => item.id === itemId);
      if (!target) {
        setSelectedGoal(fresh);
        selectedGoalRef.current = fresh;
        setGoals((prev) => prev.map((g) => (g.id === fresh.id ? fresh : g)));
        showToast('That checklist item was removed elsewhere. Refreshed goal.', 'info');
        return;
      }
      const nextList = fresh.checklist.map((item) =>
        item.id === itemId ? { ...item, done: !item.done } : item,
      );
      const updated = await api.updateGoal(reqGoalId, { checklist: nextList });
      if (activeProjectRef.current !== reqProject) return;
      setGoals((prev) => prev.map((g) => (g.id === updated.id ? updated : g)));
      if (activeGoalIdRef.current !== reqGoalId) return;
      setSelectedGoal(updated);
      selectedGoalRef.current = updated;
      const [ev, filteredEv] = await Promise.all([
        api.listGoalEvidence(reqGoalId, { limit: 150 }),
        reqFilter === 'all'
          ? Promise.resolve<GoalEvidence[] | null>(null)
          : api.listGoalEvidence(reqGoalId, { source: reqFilter, limit: 150 }),
      ]);
      if (activeProjectRef.current !== reqProject || activeGoalIdRef.current !== reqGoalId) return;
      setEvidence(ev);
      if (filteredEv !== null && activeEvidenceFilterRef.current === reqFilter) {
        setTimelineEvidence(filteredEv);
      }
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Failed to update checklist', 'danger');
      }
    } finally {
      setMutating(false);
    }
  };

  const handleDeleteGoal = async (goal: Goal) => {
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    setMutating(true);
    try {
      await api.deleteGoal(reqGoalId);
      if (activeProjectRef.current !== reqProject) return;
      setGoals((prev) => prev.filter((g) => g.id !== reqGoalId));
      if (activeGoalIdRef.current === reqGoalId) {
        setSelectedGoalId(null);
        setSelectedGoal(null);
        selectedGoalRef.current = null;
      }
      showToast(`Deleted "${goal.title}"`, 'info');
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Failed to delete goal', 'danger');
      }
    } finally {
      setMutating(false);
    }
  };

  const handleAddLink = async (goal: Goal, kind: GoalLinkKind, targetId: string) => {
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    setMutating(true);
    try {
      await api.addGoalLink(reqGoalId, { target_kind: kind, target_id: targetId });
      if (activeProjectRef.current !== reqProject || activeGoalIdRef.current !== reqGoalId) return;
      setLinkPickerOpen(false);
      await fetchDetail(reqGoalId, { isRefresh: true });
      showToast('Link added', 'success');
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Failed to add link', 'danger');
      }
    } finally {
      setMutating(false);
    }
  };

  const handleRemoveLink = async (goal: Goal, link: GoalLink) => {
    const reqProject = activeProjectRef.current;
    const reqGoalId = goal.id;
    setMutating(true);
    try {
      await api.removeGoalLink(reqGoalId, link.target_kind, link.target_id);
      if (activeProjectRef.current !== reqProject || activeGoalIdRef.current !== reqGoalId) return;
      await fetchDetail(reqGoalId, { isRefresh: true });
      showToast('Link removed', 'info');
    } catch (err) {
      if (activeProjectRef.current === reqProject && activeGoalIdRef.current === reqGoalId) {
        showToast(err instanceof Error ? err.message : 'Failed to remove link', 'danger');
      }
    } finally {
      setMutating(false);
    }
  };

  const cardStyle = {
    backgroundColor: colors.surface,
    borderRadius: radius.lg,
    borderCurve: 'continuous' as const,
    borderWidth: 1,
    borderColor: colors.border,
    padding: spacing.md,
    width: '100%' as const,
    minWidth: 0,
    overflow: 'hidden' as const,
  };

  const subCardStyle = {
    backgroundColor: colors.surfaceMuted,
    borderRadius: radius.md,
    borderCurve: 'continuous' as const,
    borderWidth: 1,
    borderColor: colors.borderSubtle,
    padding: spacing.md,
    width: '100%' as const,
    minWidth: 0,
    overflow: 'hidden' as const,
    gap: spacing.sm,
  };

  const goalEditorModal = (
    <GoalEditorModal
      key="goal-editor-modal"
      visible={createOpen}
      projectSlug={projectSlug}
      projectName={projectName}
      onClose={() => setCreateOpen(false)}
      onCreated={(created) => {
        setGoals((prev) => [created, ...prev.filter((g) => g.id !== created.id)]);
        setSelectedGoalId(created.id);
      }}
      onStartedThread={(thread) => {
        router.push(`/thread/${encodeURIComponent(thread.id)}`);
      }}
    />
  );

  // --- DEDICATED GOAL DETAIL PAGE ---
  if (selectedGoalId !== null) {
    const goal =
      (selectedGoal &&
      selectedGoal.id === selectedGoalId &&
      selectedGoal.project_slug === projectSlug
        ? selectedGoal
        : null) ??
      goals.find((g) => g.id === selectedGoalId && g.project_slug === projectSlug) ??
      null;

    const canPause = canWrite && goal?.status === 'active';
    const confirmingPause = canPause && confirmPauseId === goal?.id;
    const canActivate = isAdmin && goal && (goal.status === 'draft' || goal.status === 'paused' || goal.status === 'stalled');
    const canMarkMet = isAdmin && goal && (goal.status === 'active' || goal.status === 'paused' || goal.status === 'stalled');
    const canArchive = isAdmin && goal && goal.status !== 'archived';
    const projectSettings = projectDispatchSettings.find(
      (p) => p.project_slug.toLowerCase() === projectSlug.toLowerCase(),
    );
    // Mirrors the dispatcher: dispatch.toml must allow agent edits and no live setting may cap them.
    const projectAgentEdits =
      projectSettings?.max_permission_profile !== 'read_review_reply' &&
      (projectSettings?.local
        ? projectSettings.local.allow_agent_worktree_edit &&
          (projectSettings.allow_agent_worktree_edit ?? true)
        : projectSettings?.allow_agent_worktree_edit ?? false);

    const pickerCandidates: { id: string; title: string; subtitle: string }[] =
      linkKind === 'milestone'
        ? projectMilestones.map((m) => ({ id: m.id, title: m.title, subtitle: m.status }))
        : linkKind === 'thread'
          ? linkableProjectThreads.map((t) => ({ id: t.id, title: t.title, subtitle: t.category }))
          : projectItems.map((i) => ({
              id: i.id,
              title: i.pr_number ? `PR #${i.pr_number} · ${i.title}` : i.title,
              subtitle: i.status,
            }));

    return (
      <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={refreshing}
        onRefresh={handleRefresh}
        style={{
          flex: 1,
          borderTopWidth: 1,
          borderTopColor: colors.border,
        }}
        contentContainerStyle={{
          padding: isDesktop ? spacing.lg : spacing.md,
          paddingBottom: spacing.xxl + 24,
          gap: spacing.md,
          width: '100%',
        }}
      >
        {/* Back navigation bar */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
            width: '100%',
          }}
        >
          <Pressable
            accessibilityRole="button"
            onPress={() => setSelectedGoalId(null)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.full,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surface,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Icon name="chevron-left" size={14} color={colors.text} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              All Goals
            </Text>
          </Pressable>
          <Text
            numberOfLines={1}
            style={[typography.caption, { color: colors.textMuted, flexShrink: 1, minWidth: 0 }]}
          >
            {`Work › Goals${goal ? ` › ${goal.title}` : ''}`}
          </Text>
        </View>

        {!goal || (detailLoading && !selectedGoal) ? (
          <View style={[cardStyle, { alignItems: 'center', padding: spacing.xxl, gap: spacing.sm }]}>
            <BridgeLoader size={26} />
            <Text style={[typography.caption, { color: colors.textMuted }]}>Loading goal…</Text>
          </View>
        ) : (
          <>
            {(() => {
              const canEditBudgetAndCadence = isAdmin || (canWrite && goal.status === 'draft');
              const canEditAutonomy = Boolean(isAdmin && goal.autonomy);
              const canOpenSettings = canEditBudgetAndCadence || canEditAutonomy;
              const detailWork = resolveGoalActiveWork(goal, projectItems, activeRuns);
              const detailWorkSummary = formatGoalActiveWorkSummary(detailWork);
              return (
                <>
            {settingsTop !== null && canOpenSettings ? (
              <GoalSettingsModal
                topOffset={settingsTop}
                dailyTurnBudget={goal.daily_turn_budget}
                checkinCadence={goal.checkin_cadence}
                stopAfterFlatCheckins={goal.stop_after_flat_checkins}
                canEditBudgetAndCadence={canEditBudgetAndCadence}
                autonomy={goal.autonomy}
                canEditAutonomy={canEditAutonomy}
                projectAgentEdits={projectAgentEdits}
                projectAutoMerge={projectSettings?.auto_merge === true}
                saving={mutating}
                onSaveGoalSettings={(patch) => void handleSaveGoalSettings(goal, patch)}
                onChangeAutonomy={(patch) => void handleAutonomyChange(goal, patch)}
                onClose={() => setSettingsTop(null)}
              />
            ) : null}

            {/* Detail Header Card */}
            <View style={[cardStyle, { gap: spacing.md }]}>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, alignItems: 'center' }}>
                <Badge label={goalStatusLabel(goal.status)} tone={goalStatusTone(goal.status)} />
                {goal.autonomy ? (
                  <Badge
                    label={goal.autonomy.auto_merge ? 'Auto-merge PRs' : 'Approval card per PR'}
                    tone="neutral"
                    icon="shield"
                  />
                ) : null}
                <Badge label={goalCadenceLabel(goal.checkin_cadence)} tone="muted" icon="clock" />
                {goal.verify_suite ? (
                  <Badge label={`suite: ${goal.verify_suite}`} tone="accent" mono />
                ) : null}
                {canOpenSettings ? (
                  <View ref={gearRef} collapsable={false} style={{ marginLeft: 'auto' }}>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Goal settings"
                      onPress={handleOpenSettings}
                      style={({ pressed }) => ({
                        width: MIN_TOUCH_TARGET,
                        height: MIN_TOUCH_TARGET,
                        alignItems: 'center',
                        justifyContent: 'center',
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: settingsTop !== null ? colors.accentBorder : colors.border,
                        backgroundColor:
                          settingsTop !== null || pressed ? colors.accentSoft : colors.surface,
                      })}
                    >
                      <Icon
                        name="settings"
                        size={18}
                        filled={settingsTop !== null}
                        color={settingsTop !== null ? colors.accent : colors.textSecondary}
                      />
                    </Pressable>
                  </View>
                ) : null}
              </View>

              <View style={{ gap: 4 }}>
                <Text style={[typography.title, { color: colors.text }]}>{goal.title}</Text>
                {goal.statement ? (
                  <Text style={[typography.subhead, { color: colors.textSecondary }]}>
                    {goal.statement}
                  </Text>
                ) : null}
              </View>

              {detailWork.liveRuns.length > 0 || detailWorkSummary ? (
                <View
                  style={{
                    padding: spacing.sm + 2,
                    borderRadius: radius.md,
                    backgroundColor:
                      detailWork.liveRuns.length > 0 ? colors.accentSoft : colors.surfaceMuted,
                    borderWidth: 1,
                    borderColor:
                      detailWork.liveRuns.length > 0 ? colors.accentBorder : colors.borderSubtle,
                    gap: spacing.xs,
                  }}
                >
                  {detailWork.liveRuns.length > 0 ? (
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6, alignItems: 'center' }}>
                      {detailWork.liveRuns.slice(0, 4).map((run) => (
                        <ActiveRunPill
                          key={run.id}
                          run={run}
                          agentLabel={agentLabelById.get(run.agent_id.toLowerCase())}
                          onPress={(runId) => openRunInspector(runId)}
                        />
                      ))}
                      {detailWork.liveRuns.length > 4 ? (
                        <Badge
                          label={`+${detailWork.liveRuns.length - 4} more`}
                          tone="accent"
                        />
                      ) : null}
                    </View>
                  ) : null}
                  {detailWork.liveRuns.length > 0 ? (
                    <Text
                      numberOfLines={1}
                      style={[typography.caption, { color: colors.textSecondary }]}
                    >
                      {`Working on ${resolveGoalRunTargetLabel(detailWork.liveRuns[0], goal, projectItems)}`}
                    </Text>
                  ) : null}
                  {detailWorkSummary ? (
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                      {detailWorkSummary}
                    </Text>
                  ) : null}
                </View>
              ) : null}

              <View style={{ gap: 6 }}>
                <View
                  style={{
                    flexDirection: 'row',
                    justifyContent: 'space-between',
                    alignItems: 'baseline',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Text style={[typography.headline, typography.tabular, { color: colors.text }]}>
                    {formatGoalHeadlineValue(goal)}
                  </Text>
                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                    {formatGoalTargetText(goal)}
                  </Text>
                </View>
                <View
                  style={{
                    height: 8,
                    borderRadius: radius.full,
                    backgroundColor: colors.neutralSoft,
                    overflow: 'hidden',
                    width: '100%',
                  }}
                >
                  <View
                    style={{
                      height: '100%',
                      width: `${goal.progress_pct ?? 0}%`,
                      borderRadius: radius.full,
                      backgroundColor: goal.status === 'paused' ? colors.warning : colors.accent,
                    }}
                  />
                </View>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {formatGoalProgressNote(goal)}
                </Text>
              </View>

              {confirmingPause ? (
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
                    Pause this goal?
                  </Text>
                  <Text style={[typography.subhead, { color: colors.textSecondary }]}>
                    {`No new check-ins start until it is resumed.${isAdmin ? '' : ' Only an admin can resume it.'}`}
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
                      disabled={mutating}
                      onPress={() => setConfirmPauseId(null)}
                      style={({ pressed }) => ({
                        minHeight: MIN_TOUCH_TARGET,
                        justifyContent: 'center',
                        paddingHorizontal: spacing.lg,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                        opacity: mutating ? 0.5 : 1,
                      })}
                    >
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        Keep active
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      disabled={mutating}
                      onPress={() => void handleStatusChange(goal, 'paused')}
                      style={({ pressed }) => ({
                        minHeight: MIN_TOUCH_TARGET,
                        justifyContent: 'center',
                        paddingHorizontal: spacing.lg,
                        borderRadius: radius.md,
                        backgroundColor: colors.accent,
                        opacity: mutating ? 0.5 : pressed ? 0.85 : 1,
                      })}
                    >
                      <Text
                        style={[typography.subhead, { color: colors.onAccent, fontWeight: '600' }]}
                      >
                        Pause goal
                      </Text>
                    </Pressable>
                  </View>
                </View>
              ) : null}

              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {goal.thread_id ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`Open discussion thread for ${goal.title}`}
                    onPress={() => router.push(`/thread/${encodeURIComponent(goal.thread_id!)}`)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      justifyContent: 'center',
                      borderRadius: radius.md,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Icon name="chat" size={14} color={colors.text} />
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                      Goal Thread
                    </Text>
                  </Pressable>
                ) : null}
                {isAdmin && goal.status === 'active' ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`Run check-in for ${goal.title}`}
                    disabled={runningCheckin || mutating}
                    onPress={() => void handleRunCheckin(goal)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      justifyContent: 'center',
                      borderRadius: radius.md,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: runningCheckin || mutating ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    {runningCheckin ? (
                      <BridgeLoader size={12} tone="accent" accessibilityLabel="Running check-in" />
                    ) : (
                      <Icon name="sparkles" size={13} color={colors.accent} />
                    )}
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      {runningCheckin ? 'Running…' : 'Run Check-in'}
                    </Text>
                  </Pressable>
                ) : null}
                {canPause && !confirmingPause ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={mutating}
                    onPress={() => setConfirmPauseId(goal.id)}
                    style={({ pressed }) => ({
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      justifyContent: 'center',
                      borderRadius: radius.md,
                      backgroundColor: colors.warningSoft,
                      borderWidth: 1,
                      borderColor: colors.warningBorder,
                      opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                      Pause
                    </Text>
                  </Pressable>
                ) : null}
                {canActivate ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={mutating}
                    onPress={() => void handleStatusChange(goal, 'active')}
                    style={({ pressed }) => ({
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      justifyContent: 'center',
                      borderRadius: radius.md,
                      backgroundColor: colors.accent,
                      opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      {goal.status === 'draft' ? 'Activate Goal' : 'Resume Goal'}
                    </Text>
                  </Pressable>
                ) : null}
                {canMarkMet ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={mutating}
                    onPress={() => void handleStatusChange(goal, 'met')}
                    style={({ pressed }) => ({
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      justifyContent: 'center',
                      borderRadius: radius.md,
                      backgroundColor: colors.successSoft,
                      borderWidth: 1,
                      borderColor: colors.successBorder,
                      opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                      Mark Met
                    </Text>
                  </Pressable>
                ) : null}
                {canArchive ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={mutating}
                    onPress={() => void handleStatusChange(goal, 'archived')}
                    style={({ pressed }) => ({
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      justifyContent: 'center',
                      borderRadius: radius.md,
                      backgroundColor: colors.surfaceMuted,
                      borderWidth: 1,
                      borderColor: colors.border,
                      opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                      Archive
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            </View>

            {/* Responsive 2-column workbench (stacks cleanly on phone width) */}
            <View
              style={{
                flexDirection: isDesktop ? 'row' : 'column',
                alignItems: 'stretch',
                gap: spacing.md,
                width: '100%',
              }}
            >
              {/* Primary Column */}
              <View style={{ flex: isDesktop ? 1.5 : undefined, gap: spacing.md, minWidth: 0 }}>
                {goal.kind === 'checklist' ? (
                  <View style={subCardStyle}>
                    <View
                      style={{
                        flexDirection: 'row',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        QUALITATIVE CHECKLIST
                      </Text>
                      <Badge
                        label={`${goal.checklist.filter((c) => c.done).length}/${goal.checklist.length} ticked`}
                        tone="accent"
                      />
                    </View>
                    {goal.checklist.length === 0 ? (
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        No checklist items defined yet.
                      </Text>
                    ) : (
                      goal.checklist.map((item) => (
                        <Pressable
                          key={item.id}
                          accessibilityRole="checkbox"
                          accessibilityState={{ checked: item.done, disabled: !isAdmin || mutating }}
                          disabled={!isAdmin || mutating}
                          onPress={() => void handleToggleChecklist(goal, item.id)}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'flex-start',
                            gap: spacing.sm,
                            padding: spacing.sm,
                            borderRadius: radius.md,
                            backgroundColor: colors.surface,
                            borderWidth: 1,
                            borderColor: item.done ? colors.successBorder : colors.borderSubtle,
                            opacity: pressed ? 0.78 : 1,
                          })}
                        >
                          <Icon
                            name={item.done ? 'check-circle' : 'clock'}
                            size={16}
                            color={item.done ? colors.success : colors.textMuted}
                          />
                          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                            <Text
                              style={[
                                typography.subhead,
                                {
                                  color: item.done ? colors.textMuted : colors.text,
                                  textDecorationLine: item.done ? 'line-through' : 'none',
                                },
                              ]}
                            >
                              {item.text}
                            </Text>
                            {item.proof ? (
                              <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                                {item.proof}
                              </Text>
                            ) : null}
                          </View>
                        </Pressable>
                      ))
                    )}
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {isAdmin
                        ? 'Tap an item to tick or untick it (recorded in the evidence timeline).'
                        : 'Only an admin can tick qualitative checklist items.'}
                    </Text>
                  </View>
                ) : (
                  <View style={subCardStyle}>
                    <View
                      style={{
                        flexDirection: 'row',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        {(goal.metric_name || 'METRIC').toUpperCase()} TREND
                      </Text>
                      <Badge
                        label={`Base ${formatMetricValue(goal.baseline_value, goal.metric_unit)} → ${formatMetricValue(goal.current_value, goal.metric_unit)}`}
                        tone="accent"
                      />
                    </View>
                    <GoalsTrendChart goal={goal} evidence={evidence} />
                  </View>
                )}

                {/* Append-only Evidence Timeline */}
                <View style={subCardStyle}>
                  <View
                    style={{
                      flexDirection: 'row',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      EVIDENCE TIMELINE (APPEND-ONLY)
                    </Text>
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 4 }}>
                      {(
                        [
                          { key: 'all', label: 'All' },
                          { key: 'hub_measured', label: 'Measured' },
                          { key: 'hypothesis', label: 'Hypotheses' },
                          { key: 'checklist', label: 'Checklist' },
                        ] as const
                      ).map((tab) => {
                        const active = evidenceFilter === tab.key;
                        return (
                          <Pressable
                            key={tab.key}
                            accessibilityRole="button"
                            accessibilityState={{ selected: active }}
                            onPress={() => handleSelectEvidenceFilter(tab.key)}
                            style={({ pressed }) => ({
                              paddingHorizontal: 9,
                              paddingVertical: 4,
                              borderRadius: radius.full,
                              borderWidth: 1,
                              borderColor: active ? colors.accentBorder : colors.border,
                              backgroundColor: active ? colors.accentSoft : colors.surface,
                              opacity: pressed ? 0.78 : 1,
                            })}
                          >
                            <Text
                              style={[
                                typography.caption,
                                {
                                  color: active ? colors.accent : colors.textMuted,
                                  fontWeight: active ? '700' : '600',
                                },
                              ]}
                            >
                              {tab.label}
                            </Text>
                          </Pressable>
                        );
                      })}
                    </View>
                  </View>

                  {timelineLoading ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      Loading filtered evidence…
                    </Text>
                  ) : displayedEvidence.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No evidence entries match this filter yet.
                    </Text>
                  ) : (
                    displayedEvidence.map((ev) => (
                      <View
                        key={ev.id}
                        style={{
                          padding: spacing.sm,
                          borderRadius: radius.md,
                          backgroundColor: colors.surface,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                          gap: 4,
                        }}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            justifyContent: 'space-between',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <Text style={[typography.subhead, typography.tabular, { color: colors.text, fontWeight: '700' }]}>
                            {ev.source === 'checklist'
                              ? 'Checklist update'
                              : formatMetricValue(ev.value, goal.metric_unit)}
                          </Text>
                          <Badge
                            label={goalEvidenceSourceLabel(ev.source)}
                            tone={
                              ev.source === 'hub_measured'
                                ? 'success'
                                : ev.source === 'hypothesis'
                                  ? 'warning'
                                  : 'accent'
                            }
                          />
                        </View>
                        {ev.summary ? (
                          <Text style={[typography.caption, { color: colors.textSecondary }]}>
                            {ev.summary}
                          </Text>
                        ) : null}
                        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, alignItems: 'center' }}>
                          {ev.commit_sha ? (
                            <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                              {shortSha(ev.commit_sha)}
                            </Text>
                          ) : null}
                          <Text style={[typography.caption, { color: colors.textMuted }]}>
                            {`by ${ev.recorded_by} · ${formatRelativeTime(ev.created_at)}`}
                          </Text>
                          {ev.source === 'hypothesis' ? (
                            <Text style={[typography.caption, { color: colors.warning }]}>
                              Does not move progress
                            </Text>
                          ) : null}
                        </View>
                      </View>
                    ))
                  )}
                </View>
              </View>

              {/* Secondary Column */}
              <View style={{ flex: isDesktop ? 1 : undefined, gap: spacing.md, minWidth: 0 }}>
                <View style={subCardStyle}>
                  <View
                    style={{
                      flexDirection: 'row',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      BUDGET &amp; STOP CONDITIONS
                    </Text>
                    {canEditBudgetAndCadence ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel="Edit goal budget and settings"
                        onPress={handleOpenSettings}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 3,
                          borderRadius: radius.full,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          opacity: pressed ? 0.75 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                          Edit
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>
                  <Text style={[typography.subhead, typography.tabular, { color: colors.text, fontWeight: '700' }]}>
                    {`${goal.daily_turn_budget} turns / day (UTC) · daily turn budget`}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {`Auto-pauses after ${goal.stop_after_flat_checkins} flat check-in${goal.stop_after_flat_checkins === 1 ? '' : 's'} without measured improvement.`}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Pauses and requests owner sign-off when the target is met, and honors global dispatcher pause.
                  </Text>
                </View>

                <View style={subCardStyle}>
                  <View
                    style={{
                      flexDirection: 'row',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      {`LINKED WORK (${goal.links.length})`}
                    </Text>
                    {canWrite ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => {
                          setLinkKind('item');
                          setLinkPickerOpen(true);
                        }}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 4,
                          borderRadius: radius.full,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Icon name="plus" size={12} color={colors.text} />
                        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                          Link
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>

                  {goal.links.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No linked milestones, tasks, or threads yet.
                    </Text>
                  ) : (
                    goal.links.map((link) => {
                      const info = resolveLinkLabel(link);
                      return (
                        <View
                          key={`${link.target_kind}:${link.target_id}`}
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: spacing.xs,
                            padding: spacing.sm,
                            borderRadius: radius.md,
                            backgroundColor: colors.surface,
                            borderWidth: 1,
                            borderColor: colors.borderSubtle,
                          }}
                        >
                          <Pressable
                            accessibilityRole={info.route ? 'link' : 'text'}
                            disabled={!info.route}
                            onPress={() => {
                              if (info.route) router.push(info.route as never);
                            }}
                            style={{ flex: 1, minWidth: 0, flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}
                          >
                            <Badge label={info.kindLabel} tone="muted" />
                            <Text
                              numberOfLines={2}
                              style={[
                                typography.caption,
                                {
                                  color: info.route ? colors.accent : colors.text,
                                  fontWeight: '600',
                                  flexShrink: 1,
                                },
                              ]}
                            >
                              {info.label}
                            </Text>
                          </Pressable>
                          {canWrite ? (
                            <Pressable
                              accessibilityRole="button"
                              accessibilityLabel={`Remove link ${info.label}`}
                              disabled={mutating}
                              onPress={() => void handleRemoveLink(goal, link)}
                              style={({ pressed }) => ({
                                padding: 4,
                                opacity: pressed ? 0.6 : 1,
                              })}
                            >
                              <Icon name="close" size={14} color={colors.textMuted} />
                            </Pressable>
                          ) : null}
                        </View>
                      );
                    })
                  )}
                </View>

                <View style={subCardStyle}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    PERMISSIONS &amp; TRUST
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {goal.autonomy?.auto_merge
                      ? '• PR merging: PRs may auto-merge when the project allows it.'
                      : '• PR merging: Each goal PR needs your approval card.'}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {'• Progress: Only passing hub verification runs move numeric goals.'}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {'• Check-ins: Scheduled rounds and automatic pauses are planned once check-in automation lands.'}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {`Created by ${goal.created_by} · ${formatRelativeTime(goal.created_at)}`}
                  </Text>
                </View>

                {isAdmin ? (
                  <View style={[subCardStyle, { borderColor: colors.dangerBorder }]}>
                    {confirmDelete ? (
                      <View style={{ gap: spacing.xs }}>
                        <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                          Delete this goal and its append-only evidence history?
                        </Text>
                        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                          <Pressable
                            accessibilityRole="button"
                            disabled={mutating}
                            onPress={() => void handleDeleteGoal(goal)}
                            style={({ pressed }) => ({
                              paddingHorizontal: spacing.md,
                              minHeight: 34,
                              justifyContent: 'center',
                              borderRadius: radius.md,
                              backgroundColor: colors.danger,
                              opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                            })}
                          >
                            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                              Confirm Delete
                            </Text>
                          </Pressable>
                          <Pressable
                            accessibilityRole="button"
                            onPress={() => setConfirmDelete(false)}
                            style={({ pressed }) => ({
                              paddingHorizontal: spacing.md,
                              minHeight: 34,
                              justifyContent: 'center',
                              borderRadius: radius.md,
                              borderWidth: 1,
                              borderColor: colors.border,
                              backgroundColor: colors.surface,
                              opacity: pressed ? 0.78 : 1,
                            })}
                          >
                            <Text style={[typography.caption, { color: colors.textSecondary }]}>
                              Cancel
                            </Text>
                          </Pressable>
                        </View>
                      </View>
                    ) : (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setConfirmDelete(true)}
                        style={({ pressed }) => ({
                          minHeight: 34,
                          justifyContent: 'center',
                          alignItems: 'center',
                          borderRadius: radius.md,
                          borderWidth: 1,
                          borderColor: colors.dangerBorder,
                          backgroundColor: colors.dangerSoft,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                          Delete Goal
                        </Text>
                      </Pressable>
                    )}
                  </View>
                ) : null}
              </View>
            </View>
                </>
              );
            })()}
          </>
        )}

        {/* Link Picker Modal */}
        <Modal
          visible={linkPickerOpen}
          animationType="slide"
          presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
          transparent={Platform.OS !== 'ios'}
          allowSwipeDismissal={Platform.OS === 'ios'}
          onRequestClose={() => setLinkPickerOpen(false)}
        >
          <View
            style={{
              flex: 1,
              backgroundColor: Platform.OS === 'ios' ? colors.surface : colors.overlay,
              justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'center',
              alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
              padding: Platform.OS === 'ios' ? 0 : spacing.md,
            }}
          >
            <View
              style={{
                flex: Platform.OS === 'ios' ? 1 : undefined,
                width: '100%',
                maxWidth: Platform.OS === 'ios' ? undefined : 480,
                maxHeight: Platform.OS === 'ios' ? undefined : '82%',
                backgroundColor: colors.surface,
                borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
                overflow: 'hidden',
              }}
            >
              <ModalHeader
                title="Link to Goal"
                left={
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => setLinkPickerOpen(false)}
                    style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center' }}
                  >
                    <Text style={[typography.subhead, { color: colors.textSecondary }]}>Close</Text>
                  </Pressable>
                }
              />
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, padding: spacing.md }}>
                {(
                  [
                    { key: 'item', label: 'Tasks & PRs' },
                    { key: 'milestone', label: 'Milestones' },
                    { key: 'thread', label: 'Threads' },
                  ] as const
                ).map((opt) => {
                  const active = linkKind === opt.key;
                  return (
                    <Pressable
                      key={opt.key}
                      accessibilityRole="button"
                      onPress={() => setLinkKind(opt.key)}
                      style={{
                        paddingHorizontal: spacing.md,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          { color: active ? colors.accent : colors.textSecondary, fontWeight: '600' },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
              <ScrollView contentContainerStyle={{ padding: spacing.md, paddingTop: 0, gap: spacing.xs }}>
                {pickerCandidates.length === 0 ? (
                  <Text style={[typography.caption, { color: colors.textMuted, padding: spacing.md }]}>
                    No items found in this project.
                  </Text>
                ) : (
                  pickerCandidates.map((cand) => {
                    const already = Boolean(
                      goal?.links.some((l) => l.target_kind === linkKind && l.target_id === cand.id),
                    );
                    return (
                      <Pressable
                        key={cand.id}
                        accessibilityRole="button"
                        disabled={already || mutating || !goal}
                        onPress={() => {
                          if (goal) void handleAddLink(goal, linkKind, cand.id);
                        }}
                        style={({ pressed }) => ({
                          padding: spacing.sm,
                          borderRadius: radius.md,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                          backgroundColor: colors.surfaceMuted,
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: spacing.sm,
                          opacity: already ? 0.5 : pressed ? 0.78 : 1,
                        })}
                      >
                        <Text
                          numberOfLines={2}
                          style={[typography.subhead, { color: colors.text, flex: 1, minWidth: 0 }]}
                        >
                          {cand.title}
                        </Text>
                        <Badge label={already ? 'Linked' : cand.subtitle} tone={already ? 'success' : 'muted'} />
                      </Pressable>
                    );
                  })
                )}
              </ScrollView>
            </View>
          </View>
        </Modal>
      </BridgeRefreshScrollView>
      {goalEditorModal}
      </View>
    );
  }

  // --- GOALS LIST VIEW ---
  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      <View style={{ flex: 1 }}>
      {/* Merged Search + Filter Header directly below the Work tab switcher */}
      <ListFilterHeader
        query={query}
        onChangeQuery={setQuery}
        placeholder="Search goals, metrics…"
        clearLabel="Clear goal search"
        filterSections={goalFilterSections}
        summary={`${filteredGoals.length + filteredDraftSessions.length} shown · ${kpis.active} active · ${kpis.totalBudget} turns/day`}
        rightAction={
          canWrite ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="New Goal"
              onPress={() => setCreateOpen(true)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 38,
                paddingHorizontal: spacing.md,
                borderRadius: radius.full,
                backgroundColor: colors.accent,
                opacity: pressed ? 0.8 : 1,
                flexShrink: 0,
              })}
            >
              <Icon name="plus" size={14} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                New Goal
              </Text>
            </Pressable>
          ) : null
        }
      />

      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={refreshing}
        onRefresh={handleRefresh}
        style={{ flex: 1 }}
        contentContainerStyle={{
          padding: isDesktop ? spacing.lg : spacing.md,
          paddingBottom: spacing.xxl + 24,
          gap: spacing.md,
          width: '100%',
        }}
      >
        {/* Responsive KPI Strip (wraps cleanly, zero horizontal scroll) */}
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm, width: '100%' }}>
        {[
          { label: 'Active Goals', value: String(kpis.active), sub: `${kpis.drafts} draft` },
          { label: 'Daily Budget Cap', value: String(kpis.totalBudget), sub: 'turns / day (UTC)' },
          { label: 'Goals Met', value: String(kpis.met), sub: 'human signed off' },
          { label: 'Paused / Stalled', value: String(kpis.paused + kpis.stalled), sub: `${kpis.stalled} stalled` },
        ].map((kpi) => (
          <View
            key={kpi.label}
            style={{
              flexGrow: 1,
              flexBasis: isDesktop ? '22%' : '45%',
              minWidth: 132,
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderWidth: 1,
              borderColor: colors.border,
              padding: spacing.sm + 2,
              gap: 2,
              overflow: 'hidden',
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted }]}>{kpi.label}</Text>
            <Text style={[typography.headline, typography.tabular, { color: colors.text }]}>
              {kpi.value}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>{kpi.sub}</Text>
          </View>
        ))}
      </View>

      {loading ? (
        <View style={[cardStyle, { alignItems: 'center', padding: spacing.xxl, gap: spacing.sm }]}>
          <BridgeLoader size={26} />
          <Text style={[typography.caption, { color: colors.textMuted }]}>Loading goals…</Text>
        </View>
      ) : loadError ? (
        <View style={[cardStyle, { alignItems: 'center', padding: spacing.xl, gap: spacing.sm }]}>
          <Icon name="alert" size={24} color={colors.warning} />
          <Text style={[typography.subhead, { color: colors.text, textAlign: 'center' }]}>
            {loadError}
          </Text>
          <Pressable
            accessibilityRole="button"
            onPress={() => void fetchGoals()}
            style={({ pressed }) => ({
              minHeight: 36,
              paddingHorizontal: spacing.md,
              justifyContent: 'center',
              borderRadius: radius.md,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surfaceRaised,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
              Retry
            </Text>
          </Pressable>
        </View>
      ) : filteredGoals.length === 0 && filteredDraftSessions.length === 0 ? (
        <View style={[cardStyle, { alignItems: 'center', padding: spacing.xxl, gap: spacing.sm }]}>
          <Icon
            name={hasActiveGoalFilter ? 'search' : 'sparkles'}
            size={28}
            color={colors.textMuted}
          />
          <Text style={[typography.headline, { color: colors.text }]}>
            {goals.length === 0 && draftSessions.length === 0 ? 'No goals yet' : 'No matching goals'}
          </Text>
          <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
            {goals.length === 0 && draftSessions.length === 0
              ? 'Define long-running objectives with hub-measured metrics or human checklists.'
              : query.trim()
                ? `No goals match "${query.trim()}".`
                : 'Try switching the status filter above.'}
          </Text>
          {hasActiveGoalFilter && (goals.length > 0 || draftSessions.length > 0) ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => {
                setQuery('');
                setStatusFilter(['all']);
              }}
              style={({ pressed }) => ({
                marginTop: spacing.xs,
                paddingHorizontal: spacing.md,
                paddingVertical: 7,
                borderRadius: radius.full,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                Clear search &amp; filters
              </Text>
            </Pressable>
          ) : null}
        </View>
      ) : (
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm, width: '100%' }}>
          {filteredDraftSessions.map((draft) => {
            const draftTitle = formatGoalDraftTitle(draft.title);
            const draftExcerpt = extractGoalDraftExcerpt(draft.body);
            const draftAgents = extractGoalDraftAgents(draft.body);
            const canDiscard = Boolean(
              canWrite &&
                caller &&
                (isAdmin || draft.author_id.toLowerCase() === caller.agent_id.toLowerCase()),
            );
            const confirmingDiscard = confirmDiscardDraftId === draft.id;
            const busyDiscard = discardingDraftId === draft.id;
            const replyLabel = `${draft.reply_count} ${draft.reply_count === 1 ? 'reply' : 'replies'}`;
            const timeLabel = formatRelativeTime(draft.last_activity_at || draft.created_at);
            const agentSummary =
              draftAgents.length === 0
                ? 'Draft session'
                : draftAgents.length <= 2
                  ? draftAgents.map((h) => `@${h}`).join(' & ')
                  : `@${draftAgents[0]} +${draftAgents.length - 1}`;
            const metaLine = `${agentSummary} · ${replyLabel} · ${timeLabel}`;

            return (
              <View
                key={`draft-session:${draft.id}`}
                style={{
                  ...cardStyle,
                  width: undefined,
                  flexGrow: 1,
                  flexBasis: isDesktop ? '47%' : '100%',
                  minWidth: isDesktop ? 280 : undefined,
                  borderColor: colors.accentBorder,
                  gap: spacing.sm,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.xs,
                  }}
                >
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`Open goal draft ${draftTitle}`}
                    onPress={() => router.push(`/thread/${encodeURIComponent(draft.id)}`)}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                      flex: 1,
                      minWidth: 0,
                    }}
                  >
                    <Badge label="Draft" tone="neutral" />
                    <Badge label="With Agents" tone="accent" icon="sparkles" />
                  </Pressable>
                  {canDiscard ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Discard goal draft ${draftTitle}`}
                      disabled={busyDiscard}
                      onPress={() =>
                        setConfirmDiscardDraftId((cur) => (cur === draft.id ? null : draft.id))
                      }
                      style={({ pressed }) => ({
                        width: 28,
                        height: 28,
                        borderRadius: radius.full,
                        alignItems: 'center',
                        justifyContent: 'center',
                        backgroundColor:
                          confirmingDiscard || pressed ? colors.surfaceRaised : 'transparent',
                        opacity: busyDiscard ? 0.45 : 1,
                      })}
                    >
                      <Icon name="close" size={13} color={colors.textMuted} />
                    </Pressable>
                  ) : null}
                </View>

                {confirmingDiscard ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: spacing.xs + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.text, fontWeight: '600', flexShrink: 1 },
                      ]}
                    >
                      Discard this draft session?
                    </Text>
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                      <Pressable
                        accessibilityRole="button"
                        disabled={busyDiscard}
                        onPress={() => setConfirmDiscardDraftId(null)}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 4,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                          Keep
                        </Text>
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Confirm discard goal draft ${draftTitle}`}
                        disabled={busyDiscard}
                        onPress={() => void handleDiscardDraftSession(draft.id)}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 4,
                          borderRadius: radius.sm,
                          backgroundColor: colors.danger,
                          opacity: busyDiscard ? 0.55 : pressed ? 0.85 : 1,
                        })}
                      >
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.onAccent, fontWeight: '700' },
                          ]}
                        >
                          {busyDiscard ? 'Discarding…' : 'Discard'}
                        </Text>
                      </Pressable>
                    </View>
                  </View>
                ) : null}

                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={`Continue crafting goal ${draftTitle}`}
                  onPress={() => router.push(`/thread/${encodeURIComponent(draft.id)}`)}
                  style={({ pressed }) => ({
                    gap: spacing.xs + 2,
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text style={[typography.headline, { color: colors.text }]}>{draftTitle}</Text>
                  {draftExcerpt ? (
                    <Text
                      numberOfLines={2}
                      style={[typography.subhead, { color: colors.textSecondary }]}
                    >
                      {draftExcerpt}
                    </Text>
                  ) : null}
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                      marginTop: 2,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.textMuted, flexShrink: 1, minWidth: 0 },
                      ]}
                    >
                      {metaLine}
                    </Text>
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 3 }}>
                      <Text
                        style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}
                      >
                        Continue
                      </Text>
                      <Icon name="chevron-right" size={12} color={colors.accent} />
                    </View>
                  </View>
                </Pressable>
              </View>
            );
          })}
          {filteredGoals.map((goal) => {
            const work = resolveGoalActiveWork(goal, projectItems, activeRuns);
            const activeSummary = formatGoalActiveWorkSummary(work);
            const topActiveItem = work.activeItems[0] ?? work.readyItems[0] ?? work.blockedItems[0];
            const hasLiveRuns = work.liveRuns.length > 0;
            const showActivityStrip =
              hasLiveRuns || activeSummary !== null || goal.status === 'active';

            return (
              <View
                key={goal.id}
                style={{
                  ...cardStyle,
                  width: undefined,
                  flexGrow: 1,
                  flexBasis: isDesktop ? '47%' : '100%',
                  minWidth: isDesktop ? 280 : undefined,
                  borderColor: hasLiveRuns ? colors.accentBorder : colors.border,
                  gap: spacing.sm,
                }}
              >
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={`Open goal ${goal.title}`}
                  onPress={() => setSelectedGoalId(goal.id)}
                  style={({ pressed }) => ({
                    gap: spacing.sm,
                    opacity: pressed ? 0.82 : 1,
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
                    <Badge label={goalStatusLabel(goal.status)} tone={goalStatusTone(goal.status)} />
                    <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                      {`${goal.daily_turn_budget} turns/day`}
                    </Text>
                  </View>

                  <Text style={[typography.headline, { color: colors.text }]}>{goal.title}</Text>

                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'baseline',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.headline, typography.tabular, { color: colors.text }]}>
                      {formatGoalHeadlineValue(goal)}
                    </Text>
                    <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                      {formatGoalTargetText(goal)}
                    </Text>
                  </View>

                  <View
                    style={{
                      height: 7,
                      borderRadius: radius.full,
                      backgroundColor: colors.neutralSoft,
                      overflow: 'hidden',
                      width: '100%',
                    }}
                  >
                    <View
                      style={{
                        height: '100%',
                        width: `${goal.progress_pct ?? 0}%`,
                        borderRadius: radius.full,
                        backgroundColor: goal.status === 'paused' ? colors.warning : colors.accent,
                      }}
                    />
                  </View>
                </Pressable>

                {showActivityStrip ? (
                  <View
                    style={{
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: spacing.xs + 3,
                      borderRadius: radius.sm,
                      backgroundColor: hasLiveRuns ? colors.accentSoft : colors.surfaceMuted,
                      borderWidth: 1,
                      borderColor: hasLiveRuns ? colors.accentBorder : colors.borderSubtle,
                      gap: 5,
                    }}
                  >
                    {hasLiveRuns ? (
                      <>
                        <View
                          style={{
                            flexDirection: 'row',
                            flexWrap: 'wrap',
                            alignItems: 'center',
                            gap: 6,
                          }}
                        >
                          {work.liveRuns.slice(0, 3).map((run) => (
                            <ActiveRunPill
                              key={run.id}
                              run={run}
                              agentLabel={agentLabelById.get(run.agent_id.toLowerCase())}
                              onPress={(runId) => openRunInspector(runId)}
                            />
                          ))}
                          {work.liveRuns.length > 3 ? (
                            <Badge label={`+${work.liveRuns.length - 3}`} tone="accent" />
                          ) : null}
                        </View>
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textSecondary }]}
                        >
                          {`Working on ${resolveGoalRunTargetLabel(work.liveRuns[0], goal, projectItems)}`}
                        </Text>
                      </>
                    ) : null}

                    {activeSummary ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setSelectedGoalId(goal.id)}
                        style={({ pressed }) => ({
                          gap: 2,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.text, fontWeight: '600' },
                          ]}
                        >
                          {activeSummary}
                        </Text>
                        {topActiveItem ? (
                          <Text
                            numberOfLines={1}
                            style={[typography.caption, { color: colors.textMuted }]}
                          >
                            {topActiveItem.pr_number
                              ? `PR #${topActiveItem.pr_number} · ${topActiveItem.title}`
                              : topActiveItem.title}
                          </Text>
                        ) : null}
                      </Pressable>
                    ) : !hasLiveRuns ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setSelectedGoalId(goal.id)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 6,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Icon name="clock" size={12} color={colors.textMuted} />
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textMuted, flex: 1 }]}
                        >
                          {`No active work yet · check-in ${goalCadenceLabel(goal.checkin_cadence).toLowerCase()}`}
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>
                ) : null}

                <Pressable
                  accessibilityRole="button"
                  onPress={() => setSelectedGoalId(goal.id)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                    opacity: pressed ? 0.78 : 1,
                  })}
                >
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.textMuted, flexShrink: 1, minWidth: 0 },
                    ]}
                  >
                    {formatGoalProgressNote(goal)}
                  </Text>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 3 }}>
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      Open
                    </Text>
                    <Icon name="chevron-right" size={12} color={colors.accent} />
                  </View>
                </Pressable>
              </View>
            );
          })}
        </View>
      )}

      </BridgeRefreshScrollView>
      </View>
      {goalEditorModal}
    </View>
  );
}
