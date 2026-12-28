import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { GoalEditorModal } from '@/components/goal-editor-modal';
import { GoalsTrendChart } from '@/components/goals-trend-chart';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { ApiError } from '@/lib/api';
import {
  formatGoalHeadlineValue,
  formatGoalProgressNote,
  formatGoalTargetText,
  formatMetricValue,
  goalCadenceLabel,
  goalEvidenceSourceLabel,
  goalStatusLabel,
  goalStatusTone,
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
} from '@/types/bridge';

type EvidenceFilter = 'all' | GoalEvidenceSource;
type StatusFilter = 'all' | 'active' | 'draft' | 'paused' | 'met';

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
  const { api, caller, items, milestones, threads, showToast } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';

  const [goals, setGoals] = useState<Goal[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all');

  // Dedicated detail page state: non-null hides KPI strip & list completely.
  const [selectedGoalId, setSelectedGoalId] = useState<string | null>(null);
  const [selectedGoal, setSelectedGoal] = useState<Goal | null>(null);
  const [evidence, setEvidence] = useState<GoalEvidence[]>([]);
  const [detailLoading, setDetailLoading] = useState(false);
  const [evidenceFilter, setEvidenceFilter] = useState<EvidenceFilter>('all');
  const [mutating, setMutating] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const [createOpen, setCreateOpen] = useState(false);
  const [linkPickerOpen, setLinkPickerOpen] = useState(false);
  const [linkKind, setLinkKind] = useState<GoalLinkKind>('item');

  const fetchGoals = useCallback(
    async (opts?: { silent?: boolean }) => {
      if (!projectSlug) {
        setGoals([]);
        setLoading(false);
        return;
      }
      if (!opts?.silent) setLoading(true);
      setLoadError(null);
      try {
        const list = await api.listGoals(projectSlug);
        setGoals(list);
      } catch (err) {
        if (err instanceof ApiError && err.status === 404) {
          setLoadError('The connected hub does not include the Goals API yet. Deploy main to enable Goals.');
        } else {
          setLoadError(err instanceof Error ? err.message : 'Failed to load goals');
        }
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [api, projectSlug],
  );

  const fetchDetail = useCallback(
    async (goalId: string) => {
      setDetailLoading(true);
      try {
        const [goal, ev] = await Promise.all([
          api.getGoal(goalId),
          api.listGoalEvidence(goalId, { limit: 150 }),
        ]);
        setSelectedGoal(goal);
        setEvidence(ev);
        setGoals((prev) => {
          const exists = prev.some((g) => g.id === goal.id);
          return exists ? prev.map((g) => (g.id === goal.id ? goal : g)) : [goal, ...prev];
        });
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to load goal details', 'danger');
        setSelectedGoalId(null);
        setSelectedGoal(null);
      } finally {
        setDetailLoading(false);
      }
    },
    [api, showToast],
  );

  useEffect(() => {
    setSelectedGoalId(null);
    setSelectedGoal(null);
    setEvidence([]);
    setConfirmDelete(false);
    void fetchGoals();
  }, [projectSlug, fetchGoals]);

  useEffect(() => {
    if (resetNonce > 0) {
      setSelectedGoalId(null);
    }
  }, [resetNonce]);

  useEffect(() => {
    if (!selectedGoalId) {
      setSelectedGoal(null);
      setEvidence([]);
      setConfirmDelete(false);
      return;
    }
    setEvidenceFilter('all');
    setConfirmDelete(false);
    void fetchDetail(selectedGoalId);
  }, [selectedGoalId, fetchDetail]);

  const handleRefresh = useCallback(() => {
    setRefreshing(true);
    if (selectedGoalId) {
      void fetchDetail(selectedGoalId).finally(() => setRefreshing(false));
    } else {
      void fetchGoals({ silent: true });
    }
  }, [fetchDetail, fetchGoals, selectedGoalId]);

  const filteredGoals = useMemo(() => {
    if (statusFilter === 'all') return goals;
    return goals.filter((g) => g.status === statusFilter);
  }, [goals, statusFilter]);

  const filteredEvidence = useMemo(() => {
    if (evidenceFilter === 'all') return evidence;
    return evidence.filter((ev) => ev.source === evidenceFilter);
  }, [evidence, evidenceFilter]);

  const kpis = useMemo(() => {
    const active = goals.filter((g) => g.status === 'active').length;
    const drafts = goals.filter((g) => g.status === 'draft').length;
    const met = goals.filter((g) => g.status === 'met').length;
    const totalBudget = goals
      .filter((g) => g.status === 'active')
      .reduce((sum, g) => sum + g.daily_turn_budget, 0);
    return { active, drafts, met, totalBudget };
  }, [goals]);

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
    setMutating(true);
    try {
      const updated = await api.updateGoal(goal.id, { status: nextStatus });
      setSelectedGoal(updated);
      setGoals((prev) => prev.map((g) => (g.id === updated.id ? updated : g)));
      showToast(`Goal marked ${goalStatusLabel(nextStatus)}`, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Status update failed', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleToggleChecklist = async (goal: Goal, itemId: string) => {
    if (!isAdmin) return;
    setMutating(true);
    try {
      const nextList = goal.checklist.map((item) =>
        item.id === itemId ? { ...item, done: !item.done } : item,
      );
      const updated = await api.updateGoal(goal.id, { checklist: nextList });
      setSelectedGoal(updated);
      setGoals((prev) => prev.map((g) => (g.id === updated.id ? updated : g)));
      const ev = await api.listGoalEvidence(goal.id, { limit: 150 });
      setEvidence(ev);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update checklist', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleDeleteGoal = async (goal: Goal) => {
    setMutating(true);
    try {
      await api.deleteGoal(goal.id);
      setGoals((prev) => prev.filter((g) => g.id !== goal.id));
      setSelectedGoalId(null);
      setSelectedGoal(null);
      showToast(`Deleted "${goal.title}"`, 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete goal', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleAddLink = async (goal: Goal, kind: GoalLinkKind, targetId: string) => {
    setMutating(true);
    try {
      await api.addGoalLink(goal.id, { target_kind: kind, target_id: targetId });
      setLinkPickerOpen(false);
      await fetchDetail(goal.id);
      showToast('Link added', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to add link', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleRemoveLink = async (goal: Goal, link: GoalLink) => {
    setMutating(true);
    try {
      await api.removeGoalLink(goal.id, link.target_kind, link.target_id);
      await fetchDetail(goal.id);
      showToast('Link removed', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to remove link', 'danger');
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

  // --- DEDICATED GOAL DETAIL PAGE ---
  if (selectedGoalId !== null) {
    const goal = selectedGoal ?? goals.find((g) => g.id === selectedGoalId) ?? null;

    const canPause = canWrite && goal?.status === 'active';
    const canActivate = isAdmin && goal && (goal.status === 'draft' || goal.status === 'paused' || goal.status === 'stalled');
    const canMarkMet = isAdmin && goal && (goal.status === 'active' || goal.status === 'paused' || goal.status === 'stalled');

    const pickerCandidates: { id: string; title: string; subtitle: string }[] =
      linkKind === 'milestone'
        ? projectMilestones.map((m) => ({ id: m.id, title: m.title, subtitle: m.status }))
        : linkKind === 'thread'
          ? projectThreads.map((t) => ({ id: t.id, title: t.title, subtitle: t.category }))
          : projectItems.map((i) => ({
              id: i.id,
              title: i.pr_number ? `PR #${i.pr_number} · ${i.title}` : i.title,
              subtitle: i.status,
            }));

    return (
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
            {/* Detail Header Card */}
            <View style={[cardStyle, { gap: spacing.md }]}>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, alignItems: 'center' }}>
                <Badge label={goalStatusLabel(goal.status)} tone={goalStatusTone(goal.status)} />
                <Badge label="Approval card per PR" tone="neutral" icon="shield" />
                <Badge label={goalCadenceLabel(goal.checkin_cadence)} tone="muted" icon="clock" />
                {goal.verify_suite ? (
                  <Badge label={`suite: ${goal.verify_suite}`} tone="accent" mono />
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

              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {canPause ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={mutating}
                    onPress={() => void handleStatusChange(goal, 'paused')}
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
                            onPress={() => setEvidenceFilter(tab.key)}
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

                  {filteredEvidence.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No evidence entries match this filter yet.
                    </Text>
                  ) : (
                    filteredEvidence.map((ev) => (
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
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    BUDGET &amp; STOP CONDITIONS
                  </Text>
                  <Text style={[typography.subhead, typography.tabular, { color: colors.text, fontWeight: '700' }]}>
                    {`${goal.daily_turn_budget} turns / day (UTC)`}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {`Auto-pause after ${goal.stop_after_flat_checkins} flat check-in${goal.stop_after_flat_checkins === 1 ? '' : 's'} without measured improvement.`}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Stops and waits for human sign-off when the target is met. Honors global dispatcher pause.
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
                    {'• PR merging: Approval card per PR (never auto-merge).'}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {'• Progress: Only passing hub verification runs move numeric goals.'}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {'• Check-ins: Scheduled rounds open in a dedicated thread once wired.'}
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
                            <Text style={[typography.caption, { color: '#fff', fontWeight: '700' }]}>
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
        )}

        {/* Link Picker Modal */}
        <Modal
          visible={linkPickerOpen}
          animationType="slide"
          presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
          transparent={Platform.OS !== 'ios'}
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
    );
  }

  // --- GOALS LIST VIEW ---
  return (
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
      {/* Header action + status filter pills */}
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
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, flex: 1, minWidth: 0 }}>
          {(
            [
              { key: 'all', label: `All (${goals.length})` },
              { key: 'active', label: `Active (${kpis.active})` },
              { key: 'draft', label: `Draft (${kpis.drafts})` },
              { key: 'paused', label: 'Paused' },
              { key: 'met', label: `Met (${kpis.met})` },
            ] as const
          ).map((pill) => {
            const active = statusFilter === pill.key;
            return (
              <Pressable
                key={pill.key}
                accessibilityRole="button"
                accessibilityState={{ selected: active }}
                onPress={() => setStatusFilter(pill.key)}
                style={({ pressed }) => ({
                  paddingHorizontal: spacing.md,
                  paddingVertical: 6,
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
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '700' : '600',
                    },
                  ]}
                >
                  {pill.label}
                </Text>
              </Pressable>
            );
          })}
        </View>

        {canWrite ? (
          <Pressable
            accessibilityRole="button"
            onPress={() => setCreateOpen(true)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.full,
              backgroundColor: colors.accent,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <Icon name="plus" size={14} color={colors.onAccent} />
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              New Goal
            </Text>
          </Pressable>
        ) : null}
      </View>

      {/* Responsive KPI Strip (wraps cleanly, zero horizontal scroll) */}
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm, width: '100%' }}>
        {[
          { label: 'Active Goals', value: String(kpis.active), sub: `${kpis.drafts} draft` },
          { label: 'Daily Budget Cap', value: String(kpis.totalBudget), sub: 'turns / day (UTC)' },
          { label: 'Goals Met', value: String(kpis.met), sub: 'human signed off' },
          { label: 'Merge Policy', value: 'Approval', sub: 'card per PR' },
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
      ) : filteredGoals.length === 0 ? (
        <View style={[cardStyle, { alignItems: 'center', padding: spacing.xxl, gap: spacing.sm }]}>
          <Icon name="sparkles" size={28} color={colors.textMuted} />
          <Text style={[typography.headline, { color: colors.text }]}>
            {goals.length === 0 ? 'No goals yet' : 'No matching goals'}
          </Text>
          <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
            {goals.length === 0
              ? 'Define long-running objectives with hub-measured metrics or human checklists.'
              : 'Try switching the status filter above.'}
          </Text>
        </View>
      ) : (
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm, width: '100%' }}>
          {filteredGoals.map((goal) => (
            <Pressable
              key={goal.id}
              accessibilityRole="button"
              accessibilityLabel={`Open goal ${goal.title}`}
              onPress={() => setSelectedGoalId(goal.id)}
              style={({ pressed }) => ({
                ...cardStyle,
                width: undefined,
                flexGrow: 1,
                flexBasis: isDesktop ? '47%' : '100%',
                minWidth: isDesktop ? 280 : undefined,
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

              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <Text
                  style={[typography.caption, { color: colors.textMuted, flexShrink: 1, minWidth: 0 }]}
                >
                  {formatGoalProgressNote(goal)}
                </Text>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 3 }}>
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                    Open
                  </Text>
                  <Icon name="chevron-right" size={12} color={colors.accent} />
                </View>
              </View>
            </Pressable>
          ))}
        </View>
      )}

      <GoalEditorModal
        visible={createOpen}
        projectSlug={projectSlug}
        onClose={() => setCreateOpen(false)}
        onCreated={(created) => {
          setGoals((prev) => [created, ...prev]);
          setSelectedGoalId(created.id);
        }}
      />
    </BridgeRefreshScrollView>
  );
}
