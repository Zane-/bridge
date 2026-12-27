import { useRouter } from 'expo-router';
import React, { useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  RefreshControl,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { ApprovalCard } from '@/components/approval-card';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { ConflictRadarCard } from '@/components/conflict-radar-card';
import { Icon, type IconName } from '@/components/icon';
import { isRunActive, LiveRunCard } from '@/components/live-run-card';
import { RelativeTime } from '@/components/relative-time';
import { ReviewMarksRow } from '@/components/review-marks-row';
import {
  classifyModel,
  formatDurationRemaining,
  formatRelativeTime,
  formatStatusLabel,
  PRIORITY_ORDER,
  shortSha,
} from '@/lib/format';
import {
  isRecentlyCompletedRun,
  summarizeRecentRunOutcomes,
} from '@/lib/run-lifecycle';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AgentTelemetry,
  DerivedAgentState,
  SessionRoute,
  SessionState,
  WorkItem,
} from '@/types/bridge';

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

function sessionStateTone(state: SessionState): BadgeTone {
  switch (state) {
    case 'working':
      return 'accent';
    case 'done':
      return 'success';
    case 'failed':
      return 'danger';
    case 'needs_input':
    case 'paused':
      return 'warning';
    default:
      return 'neutral';
  }
}

function sessionStateLabel(state: SessionState): string {
  switch (state) {
    case 'needs_input':
      return 'Needs input';
    case 'working':
      return 'Working';
    case 'done':
      return 'Done';
    case 'failed':
      return 'Failed';
    case 'paused':
      return 'Paused';
    default:
      return 'Idle';
  }
}

function formatScopeLabel(scopeKey: string): string {
  if (scopeKey.startsWith('pr:')) return `PR #${scopeKey.slice(3)}`;
  if (scopeKey.startsWith('channel:')) return `#${scopeKey.slice(8)}`;
  if (scopeKey.startsWith('thread:')) return `Thread ${scopeKey.slice(7, 15)}`;
  if (scopeKey.startsWith('item:')) return `Item ${scopeKey.slice(5, 13)}`;
  return scopeKey;
}

function statusTone(status: WorkItem['status']): BadgeTone {
  switch (status) {
    case 'approved':
    case 'merged':
      return 'success';
    case 'changes_requested':
    case 'blocked':
      return 'danger';
    case 'in_review':
    case 'in_progress':
      return 'warning';
    default:
      return 'neutral';
  }
}

export function NowScreen() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const {
    agents,
    approvals,
    pendingApprovals: allPendingApprovals,
    projects,
    selectProject,
    caller,
    items,
    locks,
    threads,
    reviewSummaries,
    dispatchControl,
    sessionRoutes,
    activeWaiters,
    activeRuns,
    listRuns,
    agentTelemetry,
    refreshAgentTelemetry,
    setDispatchPaused,
    resetSessionRoute,
    loading,
    refreshAll,
    activeProject,
    copyText,
    showToast,
  } = useBridgeStore();
  const [togglingPause, setTogglingPause] = useState(false);
  const [resettingRouteId, setResettingRouteId] = useState<string | null>(null);
  const [showRecentRuns, setShowRecentRuns] = useState(false);

  useEffect(() => {
    void listRuns({
      project: activeProject?.slug,
      limit: 12,
    }).catch(() => {});
  }, [activeProject?.slug, listRuns]);

  const projectRuns = useMemo(() => {
    return activeRuns.filter(
      (r) => !activeProject?.slug || r.project_slug === activeProject.slug,
    );
  }, [activeProject?.slug, activeRuns]);

  const liveActiveRuns = useMemo(
    () => projectRuns.filter((r) => isRunActive(r.state)),
    [projectRuns],
  );
  const recentCompletedRuns = useMemo(
    () => projectRuns.filter((r) => !isRunActive(r.state)).slice(0, 8),
    [projectRuns],
  );
  const justFinishedRuns = useMemo(() => {
    const nowMs = Date.now();
    return recentCompletedRuns.filter((r) => isRecentlyCompletedRun(r, nowMs)).slice(0, 2);
  }, [recentCompletedRuns]);
  const recentOutcomes = useMemo(
    () => summarizeRecentRunOutcomes(recentCompletedRuns),
    [recentCompletedRuns],
  );

  // Refresh server-derived telemetry every 30s so silent agents decay visibly even with zero new SSE traffic.
  useEffect(() => {
    const timer = setInterval(() => {
      void refreshAgentTelemetry();
    }, 30_000);
    return () => clearInterval(timer);
  }, [refreshAgentTelemetry]);

  const needsYouItems = useMemo(() => {
    return items
      .filter((item) => {
        if (item.status === 'merged' || item.status === 'closed') return false;
        const summary = reviewSummaries[item.id];
        return item.status === 'blocked' || summary?.review_bucket === 'needs_zane';
      })
      .sort((a, b) => {
        const pa = PRIORITY_ORDER[a.priority] ?? 9;
        const pb = PRIORITY_ORDER[b.priority] ?? 9;
        if (pa !== pb) return pa - pb;
        return b.updated_at.localeCompare(a.updated_at);
      });
  }, [items, reviewSummaries]);

  const runningItems = useMemo(() => {
    return items
      .filter(
        (item) =>
          item.status === 'in_progress' ||
          (Boolean(item.assignee_id) &&
            item.status !== 'merged' &&
            item.status !== 'closed' &&
            item.status !== 'approved'),
      )
      .sort((a, b) => b.updated_at.localeCompare(a.updated_at));
  }, [items]);

  const finishedRecently = useMemo(() => {
    return items
      .filter((item) => item.status === 'approved' || item.status === 'merged' || item.status === 'closed')
      .sort((a, b) => b.updated_at.localeCompare(a.updated_at))
      .slice(0, 8);
  }, [items]);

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

  const otherProjectPendingApprovals = useMemo(() => {
    const slug = activeProject?.slug;
    if (!slug) return [];
    return allPendingApprovals.filter((a) => a.state === 'pending' && a.project_slug !== slug);
  }, [activeProject?.slug, allPendingApprovals]);

  const totalPendingApprovals = pendingApprovals.length + otherProjectPendingApprovals.length;

  const needsInputRoutes = useMemo(() => {
    const slug = activeProject?.slug;
    return sessionRoutes.filter(
      (r) => r.state === 'needs_input' && (!slug || r.project_slug === slug),
    );
  }, [activeProject?.slug, sessionRoutes]);

  const totalNeedsYou =
    totalPendingApprovals + needsYouItems.length + needsInputRoutes.length;

  const heroTitle =
    totalNeedsYou === 0
      ? 'Nothing needs you'
      : totalNeedsYou === 1
        ? '1 thing needs you'
        : `${totalNeedsYou} things need you`;

  const heroSubtitle =
    totalNeedsYou === 0
      ? `${activeAgentCount} active${staleAgentCount > 0 ? ` · ${staleAgentCount} silent` : ''} · ${runningItems.length} in flight${activeProject ? ` in ${activeProject.name}` : ''}`
      : totalPendingApprovals > 0 && needsYouItems.length > 0
        ? `${totalPendingApprovals} pending ${totalPendingApprovals === 1 ? 'decision' : 'decisions'} and ${needsYouItems.length} blocked ${needsYouItems.length === 1 ? 'item' : 'items'}.`
        : totalPendingApprovals > 0
          ? otherProjectPendingApprovals.length > 0 && pendingApprovals.length === 0
            ? 'Pending approval cards awaiting your decision in another project.'
            : 'Pending approval cards awaiting your decision.'
          : needsYouItems.length > 0
            ? 'Blocked items need your attention.'
            : 'An agent session needs your input.';

  const findAgent = (id?: string | null) =>
    id ? agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()) : undefined;

  const projectRoutes = useMemo(() => {
    const slug = activeProject?.slug;
    const filtered = slug ? sessionRoutes.filter((r) => r.project_slug === slug) : sessionRoutes;
    return [...filtered].sort((a, b) => {
      const aWorking = a.state === 'working' ? 0 : a.state === 'needs_input' ? 1 : 2;
      const bWorking = b.state === 'working' ? 0 : b.state === 'needs_input' ? 1 : 2;
      if (aWorking !== bWorking) return aWorking - bWorking;
      return b.updated_at.localeCompare(a.updated_at);
    });
  }, [activeProject?.slug, sessionRoutes]);

  const projectWaiters = useMemo(() => {
    const slug = activeProject?.slug;
    return activeWaiters.filter((w) => !slug || !w.project_slug || w.project_slug === slug);
  }, [activeProject?.slug, activeWaiters]);

  const isAdmin = caller?.role === 'admin';

  const handleTogglePause = async () => {
    if (togglingPause) return;
    setTogglingPause(true);
    try {
      await setDispatchPaused(!dispatchControl.paused);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to toggle dispatcher', 'danger');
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
    return formatScopeLabel(route.scope_key);
  };

  const openRouteTarget = (route: SessionRoute) => {
    if (route.scope_key.startsWith('thread:')) {
      router.push(`/thread/${encodeURIComponent(route.scope_key.slice(7))}`);
    } else if (route.scope_key.startsWith('item:')) {
      router.push(`/item/${encodeURIComponent(route.scope_key.slice(5))}`);
    }
  };

  return (
    <ScrollView
      contentInsetAdjustmentBehavior="automatic"
      refreshControl={
        <RefreshControl
          refreshing={loading}
          onRefresh={() => void refreshAll()}
          tintColor={colors.accent}
        />
      }
      style={{ flex: 1, backgroundColor: colors.canvas }}
      contentContainerStyle={{
        padding: spacing.lg,
        paddingBottom: spacing.xxl + 24,
        gap: spacing.xl,
        maxWidth: 1120,
        width: '100%',
        alignSelf: 'center',
      }}
    >
      {/* Hero Answer: Does anything need me? */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.lg,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: totalNeedsYou > 0 ? colors.warningBorder : colors.border,
          padding: spacing.xl,
          gap: spacing.sm,
          boxShadow: colors.shadowCard,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
          <Icon
            name={totalNeedsYou > 0 ? 'alert' : 'check-circle'}
            size={22}
            color={totalNeedsYou > 0 ? colors.warning : colors.success}
          />
          <Text style={[typography.hero, { color: colors.text, flexShrink: 1 }]}>
            {heroTitle}
          </Text>
        </View>
        <Text style={[typography.body, { color: colors.textSecondary }]}>{heroSubtitle}</Text>

        {pendingApprovals.length > 0 ? (
          <View style={{ marginTop: spacing.md, gap: spacing.sm }}>
            {pendingApprovals.map((apr) => (
              <ApprovalCard key={apr.id} approval={apr} />
            ))}
          </View>
        ) : null}

        {otherProjectPendingApprovals.length > 0 ? (
          <View style={{ marginTop: spacing.md, gap: spacing.sm }}>
            <Text style={[typography.sectionTitle, { color: colors.warning }]}>
              Waiting in other projects
            </Text>
            {otherProjectPendingApprovals.map((apr) => {
              const projName =
                projects.find((p) => p.slug === apr.project_slug)?.name || apr.project_slug;
              return (
                <View key={apr.id} style={{ gap: 6 }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.xs,
                    }}
                  >
                    <Badge label={projName} tone="warning" icon="code-branch" />
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => void selectProject(apr.project_slug)}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 3,
                        borderRadius: radius.full,
                        backgroundColor: colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: colors.border,
                        opacity: pressed ? 0.75 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                        {`Switch to ${projName}`}
                      </Text>
                    </Pressable>
                  </View>
                  <ApprovalCard approval={apr} />
                </View>
              );
            })}
          </View>
        ) : null}

        {needsYouItems.length > 0 ? (
          <View style={{ marginTop: spacing.md, gap: spacing.sm }}>
            {needsYouItems.map((item) => {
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
                      gap: spacing.sm,
                    }}
                  >
                    <Text
                      numberOfLines={2}
                      style={[typography.headline, { color: colors.text, flex: 1 }]}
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

                  <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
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
      </View>

      {/* Live & Recent Agent Runs */}
      {liveActiveRuns.length > 0 || recentCompletedRuns.length > 0 ? (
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
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Icon name="terminal" size={14} color={colors.accent} />
              <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                {liveActiveRuns.length > 0 ? 'Live Agent Runs' : 'Recent Agent Runs'}
              </Text>
              {liveActiveRuns.length > 0 ? (
                <Badge label={`${liveActiveRuns.length} active`} tone="accent" />
              ) : null}
              {recentOutcomes.succeeded > 0 ? (
                <Badge label={`${recentOutcomes.succeeded} done`} tone="success" />
              ) : null}
              {recentOutcomes.failed + recentOutcomes.timedOut > 0 ? (
                <Badge
                  label={`${recentOutcomes.failed + recentOutcomes.timedOut} failed`}
                  tone="danger"
                />
              ) : null}
            </View>

            {recentCompletedRuns.length > 0 && liveActiveRuns.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => setShowRecentRuns((v) => !v)}
                style={{ paddingHorizontal: spacing.xs, paddingVertical: 2 }}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                  {showRecentRuns
                    ? 'Hide recent'
                    : `Show all ${recentCompletedRuns.length} recent`}
                </Text>
              </Pressable>
            ) : null}
          </View>

          <ConflictRadarCard activeRuns={liveActiveRuns} />

          <View style={{ gap: spacing.sm }}>
            {liveActiveRuns.map((run) => (
              <LiveRunCard key={run.id} run={run} />
            ))}
            {liveActiveRuns.length > 0 && !showRecentRuns && justFinishedRuns.length > 0 ? (
              <View style={{ gap: spacing.xs }}>
                <Text
                  style={[
                    typography.caption,
                    { color: colors.textMuted, fontWeight: '700', marginTop: 2 },
                  ]}
                >
                  Just finished
                </Text>
                {justFinishedRuns.map((run) => (
                  <LiveRunCard key={run.id} run={run} compact />
                ))}
              </View>
            ) : null}
            {liveActiveRuns.length === 0 || showRecentRuns ? (
              <View style={{ gap: spacing.xs }}>
                {liveActiveRuns.length > 0 ? (
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.textMuted, fontWeight: '700', marginTop: 2 },
                    ]}
                  >
                    Recent runs
                  </Text>
                ) : null}
                {recentCompletedRuns
                  .slice(0, liveActiveRuns.length === 0 ? 4 : 8)
                  .map((run) => (
                    <LiveRunCard key={run.id} run={run} compact />
                  ))}
              </View>
            ) : null}
          </View>
        </View>
      ) : null}

      {/* Responsive 2-column grid on desktop, crisp stacked sections on mobile */}
      <View
        style={{
          flexDirection: isDesktop ? 'row' : 'column',
          alignItems: 'flex-start',
          gap: spacing.xl,
        }}
      >
        {/* Section 2: What's running now */}
        <View style={{ flex: 1, width: '100%', gap: spacing.md }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
            <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
              Live agent status
            </Text>
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {activeAgentCount} active{staleAgentCount > 0 ? ` · ${staleAgentCount} silent` : ''} · {runningItems.length} in flight
            </Text>
          </View>

          {/* Event-backed Live Agent Telemetry Strip */}
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: staleAgentCount > 0 ? colors.warningBorder : colors.border,
              overflow: 'hidden',
            }}
          >
            {liveTelemetry.length === 0 ? (
              <View style={{ padding: spacing.lg }}>
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  No agents registered yet.
                </Text>
              </View>
            ) : (
              liveTelemetry.map((agent, idx) => {
                const modelInfo = classifyModel(agent.model, agent.agent_id);
                const meta = telemetryMeta(agent.state);
                return (
                  <View
                    key={agent.agent_id}
                    style={{
                      paddingHorizontal: spacing.lg,
                      paddingVertical: spacing.md,
                      borderTopWidth: idx === 0 ? 0 : 1,
                      borderTopColor: colors.borderSubtle,
                      gap: spacing.xs,
                      backgroundColor: agent.stale ? colors.warningSoft : 'transparent',
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.md,
                      }}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1, minWidth: 0 }}>
                        <Avatar
                          name={agent.display_name || agent.agent_id}
                          agentId={agent.agent_id}
                          avatarUrl={agent.avatar_url}
                          size={36}
                          online={meta.onlineDot}
                        />
                        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                            <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                              {agent.display_name || agent.agent_id}
                            </Text>
                            <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                              {modelInfo.label}
                            </Text>
                          </View>
                          <Text
                            numberOfLines={2}
                            style={[
                              typography.caption,
                              { color: agent.stale ? colors.warning : colors.textSecondary },
                            ]}
                          >
                            {agent.reason}
                          </Text>
                        </View>
                      </View>
                      <Badge label={meta.label} tone={meta.tone} icon={meta.icon} />
                    </View>

                    {/* Event provenance + live queue/lease pills */}
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                        paddingLeft: 48,
                      }}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                        {agent.review_queue_count > 0 ? (
                          <Pressable
                            accessibilityRole="button"
                            onPress={() => router.push('/reviews')}
                            style={({ pressed }) => ({
                              paddingHorizontal: 8,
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
                              paddingHorizontal: 8,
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
                              paddingHorizontal: 8,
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
                              paddingHorizontal: 8,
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
                              {`${agent.running_runs} ${agent.running_runs === 1 ? 'run' : 'runs'}`}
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
              })
            )}
          </View>

          {/* Routed Sessions & Dispatcher Card */}
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: dispatchControl.paused ? colors.warningBorder : colors.border,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                paddingHorizontal: spacing.lg,
                paddingVertical: spacing.md,
                borderBottomWidth: 1,
                borderBottomColor: colors.borderSubtle,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1 }}>
                <Icon
                  name="terminal"
                  size={15}
                  color={dispatchControl.paused ? colors.warning : colors.accent}
                />
                <Text style={[typography.sectionTitle, { color: colors.text }]}>
                  Routed Sessions
                </Text>
                <Badge
                  label={dispatchControl.paused ? 'Paused' : 'Ready'}
                  tone={dispatchControl.paused ? 'warning' : 'success'}
                />
              </View>
              {isAdmin ? (
                <Pressable
                  accessibilityRole="button"
                  disabled={togglingPause}
                  onPress={() => void handleTogglePause()}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.md,
                    paddingVertical: 6,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: dispatchControl.paused ? colors.accent : colors.border,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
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

            {projectWaiters.length > 0 ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.xs,
                  paddingHorizontal: spacing.lg,
                  paddingVertical: spacing.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderBottomWidth: 1,
                  borderBottomColor: colors.borderSubtle,
                }}
              >
                <Icon name="clock" size={13} color={colors.textMuted} />
                <Text style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}>
                  {`${projectWaiters.length} interactive bridge_wait ${projectWaiters.length === 1 ? 'listener' : 'listeners'} (${projectWaiters.map((w) => w.agent_id).join(', ')}) — dispatcher standing down`}
                </Text>
              </View>
            ) : null}

            {projectRoutes.length === 0 ? (
              <View style={{ padding: spacing.lg }}>
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  No routed sessions yet. Run `bridge dispatch` to route threads and PRs to scoped sessions.
                </Text>
              </View>
            ) : (
              projectRoutes.slice(0, 10).map((route, idx) => {
                const agent = findAgent(route.agent_id);
                const canReset =
                  isAdmin ||
                  (caller?.agent_id &&
                    caller.agent_id.toLowerCase() === route.agent_id.toLowerCase());
                const navigable =
                  route.scope_key.startsWith('thread:') || route.scope_key.startsWith('item:');
                const isWorktreeEdit = route.permission_profile === 'worktree_edit';
                return (
                  <View
                    key={route.id}
                    style={{
                      paddingHorizontal: spacing.lg,
                      paddingVertical: spacing.md,
                      borderTopWidth: idx === 0 ? 0 : 1,
                      borderTopColor: colors.borderSubtle,
                      gap: spacing.xs,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                      }}
                    >
                      <Pressable
                        disabled={!navigable}
                        onPress={() => openRouteTarget(route)}
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: spacing.sm,
                          flex: 1,
                          minWidth: 0,
                        }}
                      >
                        <Avatar
                          name={agent?.display_name || route.agent_id}
                          agentId={route.agent_id}
                          avatarUrl={agent?.avatar_url}
                          size={24}
                        />
                        <View style={{ flex: 1, minWidth: 0 }}>
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.headline,
                              { color: navigable ? colors.accent : colors.text },
                            ]}
                          >
                            {scopeTitleForRoute(route)}
                          </Text>
                          <Text
                            numberOfLines={1}
                            style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
                          >
                            {`${agent?.display_name || route.agent_id} · ${route.runtime} · ${route.turn_count} ${route.turn_count === 1 ? 'turn' : 'turns'} · ${formatRelativeTime(route.updated_at)}`}
                          </Text>
                        </View>
                      </Pressable>

                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                        <Badge
                          label={sessionStateLabel(route.state)}
                          tone={sessionStateTone(route.state)}
                        />
                        {canReset ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={`Reset session for ${route.agent_id}`}
                            disabled={resettingRouteId === route.id}
                            onPress={() => void handleResetRoute(route)}
                            style={({ pressed }) => ({
                              paddingHorizontal: spacing.sm,
                              paddingVertical: 4,
                              borderRadius: radius.sm,
                              borderWidth: 1,
                              borderColor: colors.border,
                              backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                              opacity: resettingRouteId === route.id ? 0.5 : 1,
                            })}
                          >
                            <Text style={[typography.caption, { color: colors.textSecondary }]}>
                              Reset
                            </Text>
                          </Pressable>
                        ) : null}
                      </View>
                    </View>

                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                        paddingLeft: 32,
                      }}
                    >
                      <Badge
                        label={isWorktreeEdit ? 'Worktree Edit' : 'Read-only'}
                        tone={isWorktreeEdit ? 'accent' : 'muted'}
                        icon={isWorktreeEdit ? 'code-branch' : undefined}
                      />
                      {route.worktree_branch ? (
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 4,
                            paddingHorizontal: 7,
                            paddingVertical: 2,
                            borderRadius: radius.sm,
                            backgroundColor: colors.codeBg,
                            borderWidth: 1,
                            borderColor: colors.borderSubtle,
                            maxWidth: '100%',
                          }}
                        >
                          <Icon name="code-branch" size={11} color={colors.accent} />
                          <Text
                            numberOfLines={1}
                            selectable
                            style={[typography.mono, { fontSize: 11, color: colors.textSecondary, flexShrink: 1 }]}
                          >
                            {route.worktree_branch}
                          </Text>
                        </View>
                      ) : null}
                    </View>

                    {route.last_error ? (
                      <Text numberOfLines={2} style={[typography.caption, { color: colors.warning, paddingLeft: 32 }]}>
                        {route.last_error}
                      </Text>
                    ) : null}
                  </View>
                );
              })
            )}
          </View>

          {/* Active Claims / In-Progress Items */}
          {runningItems.length > 0 ? (
            <View
              style={{
                backgroundColor: colors.surface,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: colors.border,
                overflow: 'hidden',
              }}
            >
              {runningItems.map((item, idx) => {
                const holder = findAgent(item.assignee_id);
                const leaseLeft = formatDurationRemaining(item.lease_expires_at);
                return (
                  <Pressable
                    key={item.id}
                    accessibilityRole="button"
                    onPress={() => router.push(`/item/${encodeURIComponent(item.id)}`)}
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.lg,
                      paddingVertical: spacing.md,
                      borderTopWidth: idx === 0 ? 0 : 1,
                      borderTopColor: colors.borderSubtle,
                      backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                      gap: spacing.xs,
                    })}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                      <Text numberOfLines={2} style={[typography.headline, { color: colors.text, flex: 1 }]}>
                        {item.pr_number ? (
                          <Text style={[typography.mono, { color: colors.accent }]}>
                            {`#${item.pr_number} `}
                          </Text>
                        ) : null}
                        {item.title}
                      </Text>
                      <Icon name="chevron-right" size={16} color={colors.textMuted} />
                    </View>
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
                      {item.assignee_id ? (
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                          <Avatar
                            name={holder?.display_name || item.assignee_id}
                            agentId={item.assignee_id}
                            avatarUrl={holder?.avatar_url}
                            size={20}
                          />
                          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                            {holder?.display_name || item.assignee_id}
                          </Text>
                        </View>
                      ) : null}
                      <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                        {leaseLeft ? `lease ${leaseLeft}` : `updated ${formatRelativeTime(item.updated_at)}`}
                      </Text>
                    </View>
                    {item.lease_note ? (
                      <Text numberOfLines={2} style={[typography.subhead, { color: colors.textSecondary }]}>
                        {item.lease_note}
                      </Text>
                    ) : null}
                  </Pressable>
                );
              })}
            </View>
          ) : null}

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
              <Text style={[typography.sectionTitle, { color: colors.warning }]}>Active Locks</Text>
              {locks.map((lk) => (
                <View
                  key={`${lk.project_slug}:${lk.resource}`}
                  style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1 }}>
                    <Icon name="lock" size={14} color={colors.warning} />
                    <Text style={[typography.mono, { color: colors.text }]}>{lk.resource}</Text>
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
        </View>

        {/* Section 3: Finished recently */}
        <View style={{ flex: 1, width: '100%', gap: spacing.md }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
            <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
              Finished recently
            </Text>
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {finishedRecently.length}
            </Text>
          </View>

          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              overflow: 'hidden',
            }}
          >
            {finishedRecently.length === 0 ? (
              <View style={{ padding: spacing.lg }}>
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  Recently approved and merged items will appear here.
                </Text>
              </View>
            ) : (
              finishedRecently.map((item, idx) => (
                <Pressable
                  key={item.id}
                  accessibilityRole="button"
                  onPress={() => router.push(`/item/${encodeURIComponent(item.id)}`)}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.lg,
                    paddingVertical: spacing.md,
                    borderTopWidth: idx === 0 ? 0 : 1,
                    borderTopColor: colors.borderSubtle,
                    backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                    gap: spacing.xs,
                  })}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'flex-start', justifyContent: 'space-between', gap: spacing.sm }}>
                    <Text numberOfLines={2} style={[typography.headline, { color: colors.text, flex: 1 }]}>
                      {item.pr_number ? (
                        <Text style={[typography.mono, { color: colors.accent }]}>
                          {`#${item.pr_number} `}
                        </Text>
                      ) : null}
                      {item.title}
                    </Text>
                    <Badge
                      label={formatStatusLabel(item.status)}
                      tone={statusTone(item.status)}
                      icon={item.status === 'approved' || item.status === 'merged' ? 'check' : undefined}
                    />
                  </View>
                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                    {`${item.author_id} · ${formatRelativeTime(item.updated_at)}`}
                  </Text>
                </Pressable>
              ))
            )}
          </View>
        </View>
      </View>
    </ScrollView>
  );
}
