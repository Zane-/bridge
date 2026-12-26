import { useRouter } from 'expo-router';
import React, { useMemo, useState } from 'react';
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
import { Icon } from '@/components/icon';
import { ReviewMarksRow } from '@/components/review-marks-row';
import {
  classifyModel,
  formatDurationRemaining,
  formatRelativeTime,
  formatStatusLabel,
  PRIORITY_ORDER,
  shortSha,
} from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';
import type { SessionRoute, SessionState, WorkItem } from '@/types/bridge';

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
    caller,
    items,
    locks,
    threads,
    reviewSummaries,
    dispatchControl,
    sessionRoutes,
    activeWaiters,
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

  const needsYouItems = useMemo(() => {
    return items
      .filter((item) => {
        if (item.status === 'merged' || item.status === 'closed') return false;
        const summary = reviewSummaries[item.id];
        return (
          item.status === 'blocked' ||
          item.status === 'changes_requested' ||
          summary?.review_bucket === 'needs_zane' ||
          summary?.review_status === 'Changes requested'
        );
      })
      .sort((a, b) => {
        const aBlocked = a.status === 'blocked' ? 0 : 1;
        const bBlocked = b.status === 'blocked' ? 0 : 1;
        if (aBlocked !== bBlocked) return aBlocked - bBlocked;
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

  const onlineAgents = useMemo(
    () =>
      agents
        .filter((a) => a.online)
        .sort((a, b) => a.display_name.localeCompare(b.display_name)),
    [agents],
  );

  const pendingApprovals = useMemo(() => {
    const slug = activeProject?.slug;
    return approvals.filter(
      (a) => a.state === 'pending' && (!slug || a.project_slug === slug),
    );
  }, [activeProject?.slug, approvals]);

  const needsInputRoutes = useMemo(() => {
    const slug = activeProject?.slug;
    return sessionRoutes.filter(
      (r) => r.state === 'needs_input' && (!slug || r.project_slug === slug),
    );
  }, [activeProject?.slug, sessionRoutes]);

  const totalNeedsYou =
    pendingApprovals.length + needsYouItems.length + needsInputRoutes.length;

  const heroTitle =
    totalNeedsYou === 0
      ? 'Nothing needs you'
      : totalNeedsYou === 1
        ? '1 thing needs you'
        : `${totalNeedsYou} things need you`;

  const heroSubtitle =
    totalNeedsYou === 0
      ? `${onlineAgents.length} online · ${runningItems.length} in flight${activeProject ? ` in ${activeProject.name}` : ''}`
      : pendingApprovals.length > 0 && needsYouItems.length > 0
        ? `${pendingApprovals.length} pending ${pendingApprovals.length === 1 ? 'decision' : 'decisions'} and ${needsYouItems.length} review/blocker ${needsYouItems.length === 1 ? 'item' : 'items'}.`
        : pendingApprovals.length > 0
          ? 'Pending approval cards awaiting your decision.'
          : 'Blocked items or changes requested need attention.';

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
              What&apos;s running now
            </Text>
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {onlineAgents.length} online · {runningItems.length} active
            </Text>
          </View>

          {/* Online Agents Strip */}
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
            {onlineAgents.length === 0 ? (
              <View style={{ padding: spacing.lg }}>
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  No agents online right now.
                </Text>
              </View>
            ) : (
              onlineAgents.map((agent, idx) => {
                const modelInfo = classifyModel(agent.model, agent.agent_id);
                return (
                  <View
                    key={agent.agent_id}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      paddingHorizontal: spacing.lg,
                      paddingVertical: spacing.md,
                      borderTopWidth: idx === 0 ? 0 : 1,
                      borderTopColor: colors.borderSubtle,
                      gap: spacing.md,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1, minWidth: 0 }}>
                      <Avatar
                        name={agent.display_name || agent.agent_id}
                        agentId={agent.agent_id}
                        avatarUrl={agent.avatar_url}
                        size={36}
                        online={agent.online}
                      />
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                          {agent.display_name || agent.agent_id}
                        </Text>
                        <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                          {modelInfo.label}
                          {agent.environment ? ` · ${agent.environment}` : ''}
                          {` · seen ${formatRelativeTime(agent.last_seen_at)}`}
                        </Text>
                      </View>
                    </View>
                    <Badge label="Online" tone="success" />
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

                    {route.last_error ? (
                      <Text numberOfLines={2} style={[typography.caption, { color: colors.warning }]}>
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
