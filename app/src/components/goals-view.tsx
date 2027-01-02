import { useFocusEffect, useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Pressable, Text, useWindowDimensions, View } from 'react-native';

import { ActiveRunPill } from '@/components/active-run-pill';
import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import type { BridgeFilterSection } from '@/components/bridge-filter-dropdown';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { GoalEditorModal } from '@/components/goal-editor-modal';
import { Icon } from '@/components/icon';
import { ListFilterHeader } from '@/components/list-filter-header';
import {
  extractGoalDraftAgents,
  extractGoalDraftExcerpt,
  formatGoalDraftTitle,
  isGoalDraftSessionThread,
} from '@/lib/agent-prompt-creators';
import { ApiError } from '@/lib/api';
import { formatRelativeTime } from '@/lib/format';
import {
  describeGoalMissionState,
  formatGoalActiveWorkSummary,
  formatGoalHeadlineValue,
  formatGoalProgressNote,
  formatGoalTargetText,
  goalAutonomyLevelLabel,
  goalAutonomyLevelTone,
  goalCadenceLabel,
  goalCrewRoleLabel,
  goalStatusLabel,
  goalStatusTone,
  isGoalMeetingActive,
  normalizeGoalAutonomy,
  resolveGoalActiveWork,
  resolveGoalRunTargetLabel,
  resolveGoalTurnBurn,
} from '@/lib/goals';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Goal, GoalMeeting, GoalStepSubmission } from '@/types/bridge';

interface GoalLiveMeta {
  activeMeeting: GoalMeeting | null;
  pendingSubmissionsCount: number;
  meetingThreadIds: string[];
}

export function GoalsView({
  projectSlug,
  canWrite,
}: {
  projectSlug: string;
  canWrite: boolean;
  /** Retained for caller compatibility; goals now open on their own fullscreen `/goal/[id]` route. */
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
    projects,
    threads,
    goalsRevision,
    deleteThread,
    openRunInspector,
    showToast,
  } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';

  const agentById = useMemo(() => {
    const map = new Map<string, (typeof agents)[number]>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a);
    }
    return map;
  }, [agents]);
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
  const [liveMetaByGoalId, setLiveMetaByGoalId] = useState<Record<string, GoalLiveMeta>>({});
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [statusFilter, setStatusFilter] = useState<string[]>(['all']);

  const [createOpen, setCreateOpen] = useState(false);
  const [confirmDiscardDraftId, setConfirmDiscardDraftId] = useState<string | null>(null);
  const [discardingDraftId, setDiscardingDraftId] = useState<string | null>(null);

  const listReqRef = useRef(0);
  const activeProjectRef = useRef(projectSlug);

  const hydrateLiveMeta = useCallback(
    async (list: Goal[], reqId: number, reqProject: string) => {
      const candidates = list.filter((g) => g.status === 'active' || g.status === 'paused');
      if (candidates.length === 0) {
        setLiveMetaByGoalId({});
        return;
      }
      const entries = await Promise.all(
        candidates.slice(0, 12).map(async (g): Promise<[string, GoalLiveMeta]> => {
          const [meetings, submissions] = await Promise.all([
            api.listGoalMeetings(g.id).catch(() => [] as GoalMeeting[]),
            api.listGoalStepSubmissions(g.id).catch(() => [] as GoalStepSubmission[]),
          ]);
          const activeMeeting = meetings.find((m) => isGoalMeetingActive(m)) ?? null;
          const pendingSubmissionsCount = submissions.filter(
            (s) => s.status === 'pending_review',
          ).length;
          const meetingThreadIds = meetings
            .map((m) => m.transcript_thread_id ?? '')
            .filter(Boolean);
          return [g.id, { activeMeeting, pendingSubmissionsCount, meetingThreadIds }];
        }),
      );
      if (reqId !== listReqRef.current || activeProjectRef.current !== reqProject) return;
      const next: Record<string, GoalLiveMeta> = {};
      for (const [id, meta] of entries) next[id] = meta;
      setLiveMetaByGoalId(next);
    },
    [api],
  );

  const fetchGoals = useCallback(
    async (opts?: { silent?: boolean }) => {
      const reqId = ++listReqRef.current;
      const reqProject = projectSlug;
      if (!reqProject) {
        setGoals([]);
        setLiveMetaByGoalId({});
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
        void hydrateLiveMeta(list, reqId, reqProject);
      } catch (err) {
        if (reqId !== listReqRef.current || activeProjectRef.current !== reqProject) return;
        if (err instanceof ApiError && err.status === 404) {
          setLoadError(
            'The connected hub does not include the Goals API yet. Deploy main to enable Goals.',
          );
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
    [api, hydrateLiveMeta, projectSlug],
  );

  useEffect(() => {
    activeProjectRef.current = projectSlug;
    listReqRef.current += 1;
    setGoals([]);
    setLiveMetaByGoalId({});
    setRefreshing(false);
    void fetchGoals();
  }, [projectSlug, fetchGoals]);

  const lastSeenGoalsRevisionRef = useRef(goalsRevision);
  useEffect(() => {
    if (goalsRevision === lastSeenGoalsRevisionRef.current) return;
    lastSeenGoalsRevisionRef.current = goalsRevision;
    void fetchGoals({ silent: true });
  }, [fetchGoals, goalsRevision]);

  const hasFocusedOnceRef = useRef(false);
  useFocusEffect(
    useCallback(() => {
      if (!hasFocusedOnceRef.current) {
        hasFocusedOnceRef.current = true;
        return;
      }
      void fetchGoals({ silent: true });
    }, [fetchGoals]),
  );

  const handleRefresh = useCallback(() => {
    setRefreshing(true);
    void fetchGoals({ silent: true });
  }, [fetchGoals]);

  const openGoalPage = useCallback(
    (goalId: string) => {
      router.push(`/goal/${encodeURIComponent(goalId)}` as never);
    },
    [router],
  );

  const projectItems = useMemo(
    () => items.filter((i) => i.project_slug === projectSlug),
    [items, projectSlug],
  );
  const projectThreads = useMemo(
    () => threads.filter((t) => t.project_slug === projectSlug),
    [threads, projectSlug],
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

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      <View style={{ flex: 1 }}>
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
          {/* Responsive KPI Strip */}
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
                  ? 'Define long-running objectives with autonomous planning, multi-agent syncs, and hub-verified progress.'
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
              {/* Collaborative Draft Sessions */}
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

              {/* Goal Mission Cards */}
              {filteredGoals.map((goal) => {
                const liveMeta = liveMetaByGoalId[goal.id];
                const work = resolveGoalActiveWork(
                  goal,
                  projectItems,
                  activeRuns,
                  liveMeta?.meetingThreadIds ?? [],
                );
                const activeSummary = formatGoalActiveWorkSummary(work);
                const topActiveItem =
                  work.activeItems[0] ?? work.readyItems[0] ?? work.blockedItems[0];
                const hasLiveRuns = work.liveRuns.length > 0;
                const autonomy = normalizeGoalAutonomy(goal.autonomy);
                const missionState = describeGoalMissionState({
                  goal,
                  activeWork: work,
                  activeMeeting: liveMeta?.activeMeeting,
                  pendingSubmissionsCount: liveMeta?.pendingSubmissionsCount ?? 0,
                });
                const showActivityStrip =
                  hasLiveRuns || activeSummary !== null || goal.status === 'active';
                const turnBurn = resolveGoalTurnBurn(goal);
                const cardBudgetBarColor =
                  turnBurn.budgetRatioPct >= 100
                    ? colors.danger
                    : turnBurn.budgetRatioPct >= 80
                      ? colors.warning
                      : colors.accent;

                return (
                  <View
                    key={goal.id}
                    style={{
                      ...cardStyle,
                      width: undefined,
                      flexGrow: 1,
                      flexBasis: isDesktop ? '47%' : '100%',
                      minWidth: isDesktop ? 280 : undefined,
                      borderColor:
                        hasLiveRuns || liveMeta?.activeMeeting
                          ? colors.accentBorder
                          : colors.border,
                      gap: spacing.sm,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Open goal ${goal.title}`}
                      onPress={() => openGoalPage(goal.id)}
                      style={({ pressed }) => ({
                        gap: spacing.sm,
                        opacity: pressed ? 0.82 : 1,
                      })}
                    >
                      {/* Top status + autonomy + budget strip */}
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: 5,
                            flex: 1,
                            minWidth: 0,
                          }}
                        >
                          <Badge
                            label={goalStatusLabel(goal.status)}
                            tone={goalStatusTone(goal.status)}
                          />
                          {goal.autonomy ? (
                            <Badge
                              label={goalAutonomyLevelLabel(autonomy.autonomy_level)}
                              tone={goalAutonomyLevelTone(autonomy.autonomy_level)}
                              icon="shield"
                            />
                          ) : null}
                        </View>
                        <Text
                          style={[typography.caption, typography.mono, { color: colors.textMuted }]}
                        >
                          {`${goal.daily_turn_budget} turns/day`}
                        </Text>
                      </View>

                      <Text style={[typography.headline, { color: colors.text }]}>{goal.title}</Text>

                      {/* Live Mission State Pill + Crew Pills */}
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 6 }}>
                        <Badge
                          label={missionState.label}
                          tone={missionState.tone}
                          icon={missionState.icon}
                        />
                        {autonomy.crew.slice(0, 3).map((member) => {
                          const profile = agentById.get(member.agent_id.toLowerCase());
                          return (
                            <View
                              key={member.agent_id}
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 4,
                                paddingLeft: 4,
                                paddingRight: 8,
                                paddingVertical: 2,
                                borderRadius: radius.full,
                                backgroundColor: colors.surfaceMuted,
                                borderWidth: 1,
                                borderColor: colors.borderSubtle,
                              }}
                            >
                              <Avatar
                                name={profile?.display_name || member.agent_id}
                                agentId={member.agent_id}
                                avatarUrl={profile?.avatar_url}
                                size={16}
                                online={profile?.online}
                              />
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.caption,
                                  { color: colors.textSecondary, fontSize: 11, fontWeight: '600' },
                                ]}
                              >
                                {`${profile?.display_name || member.agent_id} · ${goalCrewRoleLabel(member.role)}`}
                              </Text>
                            </View>
                          );
                        })}
                        {autonomy.crew.length > 3 ? (
                          <Badge label={`+${autonomy.crew.length - 3} crew`} tone="muted" />
                        ) : null}
                      </View>

                      {/* Progress Headline & Bar */}
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'baseline',
                          justifyContent: 'space-between',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
                        <Text
                          style={[typography.headline, typography.tabular, { color: colors.text }]}
                        >
                          {formatGoalHeadlineValue(goal)}
                        </Text>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.textMuted },
                          ]}
                        >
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
                            backgroundColor:
                              goal.status === 'paused' ? colors.warning : colors.accent,
                          }}
                        />
                      </View>

                      {/* Compact Live Turn Burn + Per-Agent Breakdown */}
                      {turnBurn.turnsUsedToday > 0 ? (
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                            paddingTop: 2,
                          }}
                        >
                          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                            <Text
                              style={[
                                typography.caption,
                                typography.tabular,
                                { color: colors.textSecondary, fontWeight: '600', fontSize: 11.5 },
                              ]}
                            >
                              {`${turnBurn.turnsUsedToday}/${goal.daily_turn_budget} turns`}
                            </Text>
                            <View
                              style={{
                                width: 52,
                                height: 5,
                                borderRadius: radius.full,
                                backgroundColor: colors.neutralSoft,
                                overflow: 'hidden',
                              }}
                            >
                              <View
                                style={{
                                  height: '100%',
                                  width: `${turnBurn.budgetRatioPct}%`,
                                  borderRadius: radius.full,
                                  backgroundColor: cardBudgetBarColor,
                                }}
                              />
                            </View>
                          </View>

                          {turnBurn.byAgent.length > 0 ? (
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                flexWrap: 'wrap',
                                gap: 4,
                                flexShrink: 1,
                                minWidth: 0,
                              }}
                            >
                              {turnBurn.byAgent.slice(0, 3).map((entry) => {
                                const label =
                                  agentLabelById.get(entry.agent_id.toLowerCase()) ||
                                  entry.agent_id;
                                return (
                                  <View
                                    key={entry.agent_id}
                                    style={{
                                      paddingHorizontal: 6,
                                      paddingVertical: 1.5,
                                      borderRadius: radius.full,
                                      backgroundColor: colors.surfaceMuted,
                                      borderWidth: 1,
                                      borderColor: colors.borderSubtle,
                                    }}
                                  >
                                    <Text
                                      numberOfLines={1}
                                      style={[
                                        typography.caption,
                                        typography.tabular,
                                        { color: colors.textSecondary, fontSize: 11, fontWeight: '600' },
                                      ]}
                                    >
                                      {`${label} ${entry.turns}`}
                                    </Text>
                                  </View>
                                );
                              })}
                              {turnBurn.byAgent.length > 3 ? (
                                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                                  {`+${turnBurn.byAgent.length - 3}`}
                                </Text>
                              ) : null}
                            </View>
                          ) : null}
                        </View>
                      ) : null}
                    </Pressable>

                    {/* Active Work & Live Agent Runs Strip */}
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
                              {`Working on ${resolveGoalRunTargetLabel(work.liveRuns[0], goal, projectItems, liveMeta?.activeMeeting ? [liveMeta.activeMeeting] : [])}`}
                            </Text>
                          </>
                        ) : null}

                        {activeSummary ? (
                          <Pressable
                            accessibilityRole="button"
                            onPress={() => openGoalPage(goal.id)}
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
                            onPress={() => openGoalPage(goal.id)}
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

                    {/* Footer */}
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => openGoalPage(goal.id)}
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
                        <Text
                          style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}
                        >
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

      <GoalEditorModal
        key="goal-editor-modal"
        visible={createOpen}
        projectSlug={projectSlug}
        projectName={projectName}
        onClose={() => setCreateOpen(false)}
        onCreated={(created) => {
          setGoals((prev) => [created, ...prev.filter((g) => g.id !== created.id)]);
          openGoalPage(created.id);
        }}
        onStartedThread={(thread) => {
          router.push(`/thread/${encodeURIComponent(thread.id)}`);
        }}
      />
    </View>
  );
}
