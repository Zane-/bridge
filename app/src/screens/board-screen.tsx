import { useRouter } from 'expo-router';
import React, { useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { ActiveRunPill } from '@/components/active-run-pill';
import { AssignRunModal } from '@/components/assign-run-modal';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { CreateTaskModal } from '@/components/create-task-modal';
import { GoalsView } from '@/components/goals-view';
import { Icon } from '@/components/icon';
import { MilestoneEditorModal } from '@/components/milestone-editor-modal';
import { RoadmapView } from '@/components/roadmap-view';
import { TasksView } from '@/components/tasks-view';
import {
  BOARD_SEGMENTS,
  DESKTOP_KANBAN_COLUMNS,
  formatDurationRemaining,
  formatRelativeTime,
  formatStatusLabel,
  PRIORITY_ORDER,
} from '@/lib/format';
import { isRunActiveState } from '@/lib/run-lifecycle';
import { matchRunsForItem } from '@/lib/run-summary';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Milestone, SessionRoute, WorkItem } from '@/types/bridge';

function statusBadgeTone(status: WorkItem['status']): BadgeTone {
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
    case 'ready':
      return 'accent';
    default:
      return 'neutral';
  }
}

function priorityTone(p: WorkItem['priority']): BadgeTone {
  if (p === 'P0') return 'danger';
  if (p === 'P1') return 'warning';
  return 'muted';
}

export function BoardScreen() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const {
    items,
    milestones,
    agents,
    caller,
    sessionRoutes,
    activeRuns,
    openRunInspector,
    activeProjectSlug,
    loading,
    refreshAll,
  } = useBridgeStore();

  const [viewMode, setViewMode] = useState<'tasks' | 'board' | 'milestones' | 'goals'>('tasks');
  const [goalsResetNonce, setGoalsResetNonce] = useState(0);
  const [manualSegment, setManualSegment] = useState<string | null>(null);
  const [createOpen, setCreateOpen] = useState(false);
  const [assignRunItem, setAssignRunItem] = useState<WorkItem | null>(null);
  const [createMilestoneId, setCreateMilestoneId] = useState<string | null>(null);
  const [milestoneModalOpen, setMilestoneModalOpen] = useState(false);
  const [editingMilestone, setEditingMilestone] = useState<Milestone | null>(null);

  useEffect(() => {
    setManualSegment(null);
  }, [activeProjectSlug]);

  const milestoneById = useMemo(() => {
    const map = new Map<string, Milestone>();
    for (const m of milestones) map.set(m.id, m);
    return map;
  }, [milestones]);

  const activeMilestonesCount = useMemo(
    () =>
      milestones.filter(
        (m) =>
          (!activeProjectSlug || m.project_slug === activeProjectSlug) &&
          m.status !== 'archived',
      ).length,
    [milestones, activeProjectSlug],
  );

  const projectItems = useMemo(() => {
    return items
      .filter((i) => !activeProjectSlug || i.project_slug === activeProjectSlug)
      .sort((a, b) => {
        const pa = PRIORITY_ORDER[a.priority] ?? 9;
        const pb = PRIORITY_ORDER[b.priority] ?? 9;
        if (pa !== pb) return pa - pb;
        return b.updated_at.localeCompare(a.updated_at);
      });
  }, [items, activeProjectSlug]);

  const subtaskCountByParent = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const i of projectItems) {
      if (i.parent_id) {
        counts[i.parent_id] = (counts[i.parent_id] ?? 0) + 1;
      }
    }
    return counts;
  }, [projectItems]);

  const defaultSegment = useMemo(() => {
    const firstNonEmpty = BOARD_SEGMENTS.find((seg) =>
      projectItems.some((item) => seg.statuses.includes(item.status)),
    );
    return firstNonEmpty?.key ?? BOARD_SEGMENTS[0].key;
  }, [projectItems]);

  const selectedSegment = manualSegment ?? defaultSegment;
  const canWrite = caller?.role !== 'read_only';

  const routesByItemId = useMemo(() => {
    const map = new Map<string, SessionRoute[]>();
    for (const r of sessionRoutes) {
      if (activeProjectSlug && r.project_slug !== activeProjectSlug) continue;
      if (r.scope_key.startsWith('item:')) {
        const iid = r.scope_key.slice(5);
        const list = map.get(iid);
        if (list) list.push(r);
        else map.set(iid, [r]);
      }
    }
    return map;
  }, [activeProjectSlug, sessionRoutes]);

  const findAgent = (id?: string | null) =>
    id ? agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()) : undefined;

  const renderWorkCard = (item: WorkItem) => {
    const ownerId = item.assignee_id || item.author_id;
    const owner = findAgent(ownerId);
    const lease = item.assignee_id ? formatDurationRemaining(item.lease_expires_at) : '';
    const ac = item.acceptance_criteria ?? [];
    const acDone = ac.filter((c) => c.done).length;
    const subtasksCount = subtaskCountByParent[item.id] ?? 0;
    const blockersCount = item.blocked_by?.length ?? 0;
    const itemLiveRuns = matchRunsForItem(item, activeRuns).filter((r) =>
      isRunActiveState(r.state),
    );
    const liveAgentIds = new Set(itemLiveRuns.map((r) => r.agent_id.toLowerCase()));
    const itemRoutes = (routesByItemId.get(item.id) ?? []).filter(
      (r) => !liveAgentIds.has(r.agent_id.toLowerCase()),
    );
    const canDispatchRun =
      canWrite && item.status !== 'merged' && item.status !== 'closed';
    const itemMilestone = item.milestone_id ? milestoneById.get(item.milestone_id) : undefined;

    return (
      <Pressable
        key={item.id}
        accessibilityRole="button"
        onPress={() => router.push(`/item/${encodeURIComponent(item.id)}`)}
        style={({ pressed }) => ({
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: itemLiveRuns.length > 0 ? colors.accentBorder : colors.border,
          padding: spacing.md,
          gap: spacing.sm,
          overflow: 'hidden',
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
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs,
              flexWrap: 'wrap',
              flex: 1,
              minWidth: 0,
            }}
          >
            <Badge label={item.priority} tone={priorityTone(item.priority)} mono />
            {item.pr_number ? (
              <Badge label={`#${item.pr_number}`} tone="accent" icon="code-branch" mono />
            ) : item.external_id ? (
              <Badge label={item.external_id} tone="neutral" mono />
            ) : (
              <Badge label={item.kind} tone="muted" />
            )}
            {itemMilestone ? (
              <Badge label={itemMilestone.title} tone="neutral" icon="sparkles" />
            ) : null}
            {item.external_readonly ? <Badge label="Mirrored" tone="muted" icon="lock" /> : null}
          </View>
          <Badge label={formatStatusLabel(item.status)} tone={statusBadgeTone(item.status)} />
        </View>

        <Text numberOfLines={2} style={[typography.headline, { color: colors.text }]}>
          {item.title}
        </Text>

        {/* Task metadata pills: AC progress, subtasks, blockers */}
        {ac.length > 0 || subtasksCount > 0 || blockersCount > 0 || item.parent_id ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {ac.length > 0 ? (
              <Badge
                label={`${acDone}/${ac.length} AC`}
                tone={acDone === ac.length ? 'success' : 'neutral'}
                icon={acDone === ac.length ? 'check' : undefined}
                mono
              />
            ) : null}
            {subtasksCount > 0 ? (
              <Badge
                label={`${subtasksCount} subtask${subtasksCount === 1 ? '' : 's'}`}
                tone="neutral"
              />
            ) : null}
            {item.parent_id ? <Badge label="Subtask" tone="muted" /> : null}
            {blockersCount > 0 ? (
              <Badge
                label={`Blocked (${blockersCount})`}
                tone="danger"
                icon="alert"
              />
            ) : null}
          </View>
        ) : null}

        {/* Active live sessions + scoped routes on this item */}
        {itemLiveRuns.length > 0 || itemRoutes.length > 0 ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs }}>
            {itemLiveRuns.map((run) => {
              const runAgent = findAgent(run.agent_id);
              return (
                <ActiveRunPill
                  key={run.id}
                  run={run}
                  agentLabel={runAgent?.display_name || run.agent_id}
                  onPress={openRunInspector}
                />
              );
            })}
            {itemRoutes.map((route) => {
              const runAgent = findAgent(route.agent_id);
              const tone: BadgeTone =
                route.state === 'working'
                  ? 'accent'
                  : route.state === 'needs_input'
                    ? 'warning'
                    : route.state === 'failed'
                      ? 'danger'
                      : 'neutral';
              return (
                <Badge
                  key={route.id}
                  label={`${runAgent?.display_name || route.agent_id}: ${route.state.replace('_', ' ')}`}
                  tone={tone}
                  icon="terminal"
                />
              );
            })}
          </View>
        ) : null}

        {/* Who is working on this? + 1-tap Assign & Run */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
            <Avatar
              name={owner?.display_name || ownerId}
              agentId={ownerId}
              avatarUrl={owner?.avatar_url}
              size={22}
              online={owner?.online}
            />
            <Text
              numberOfLines={1}
              style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}
            >
              {item.assignee_id
                ? owner?.display_name || item.assignee_id
                : `Unclaimed · ${owner?.display_name || item.author_id}`}
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            {canDispatchRun ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Assign and run ${item.title}`}
                onPress={(e) => {
                  e.stopPropagation?.();
                  setAssignRunItem(item);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 4,
                  borderRadius: radius.full,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Icon name="terminal" size={11} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11 }]}>
                  Run
                </Text>
              </Pressable>
            ) : null}
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {lease ? `lease ${lease}` : formatRelativeTime(item.updated_at)}
            </Text>
          </View>
        </View>
      </Pressable>
    );
  };

  const openNewTask = (milestoneId?: string | null) => {
    setCreateMilestoneId(milestoneId ?? null);
    setCreateOpen(true);
  };

  const openNewMilestone = () => {
    setEditingMilestone(null);
    setMilestoneModalOpen(true);
  };

  const openEditMilestone = (m: Milestone) => {
    setEditingMilestone(m);
    setMilestoneModalOpen(true);
  };

  const modeSwitcher = (
    <View
      style={{
        flexDirection: 'row',
        flexWrap: isDesktop ? 'nowrap' : 'wrap',
        alignItems: 'center',
        backgroundColor: colors.surfaceMuted,
        borderRadius: isDesktop ? radius.full : radius.md,
        borderWidth: 1,
        borderColor: colors.border,
        padding: 3,
        gap: isDesktop ? 2 : 3,
        flex: isDesktop ? undefined : 1,
        width: isDesktop ? undefined : '100%',
      }}
    >
      {(
        [
          { key: 'tasks', label: 'Tasks' },
          { key: 'board', label: 'Board' },
          {
            key: 'milestones',
            label:
              activeMilestonesCount > 0 ? `Milestones (${activeMilestonesCount})` : 'Milestones',
          },
          { key: 'goals', label: 'Goals' },
        ] as const
      ).map((tab) => {
        const active = viewMode === tab.key;
        return (
          <Pressable
            key={tab.key}
            accessibilityRole="tab"
            accessibilityState={{ selected: active }}
            onPress={() => {
              if (tab.key === 'goals' && viewMode === 'goals') {
                setGoalsResetNonce((n) => n + 1);
              }
              setViewMode(tab.key);
            }}
            style={({ pressed }) => ({
              flexGrow: isDesktop ? undefined : 1,
              flexBasis: isDesktop ? undefined : '46%',
              minWidth: isDesktop ? undefined : 0,
              alignItems: 'center',
              justifyContent: 'center',
              paddingHorizontal: spacing.md,
              paddingVertical: isDesktop ? 6 : 7,
              borderRadius: isDesktop ? radius.full : radius.sm,
              backgroundColor: active ? colors.surface : 'transparent',
              borderWidth: active ? 1 : 0,
              borderColor: active ? colors.border : 'transparent',
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <Text
              numberOfLines={1}
              style={[
                typography.caption,
                {
                  color: active ? colors.text : colors.textMuted,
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
  );

  const newTaskButton = canWrite ? (
    <Pressable
      accessibilityRole="button"
      onPress={() => openNewTask(null)}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: 6,
        minHeight: 34,
        paddingHorizontal: spacing.md,
        borderRadius: radius.full,
        backgroundColor: colors.accent,
        opacity: pressed ? 0.8 : 1,
      })}
    >
      <Icon name="plus" size={14} color={colors.onAccent} />
      <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
        New Task
      </Text>
    </Pressable>
  ) : null;

  const modals = (
    <>
      <CreateTaskModal
        visible={createOpen}
        initialMilestoneId={createMilestoneId}
        onClose={() => {
          setCreateOpen(false);
          setCreateMilestoneId(null);
        }}
        onCreated={(item) => router.push(`/item/${encodeURIComponent(item.id)}`)}
      />
      <MilestoneEditorModal
        visible={milestoneModalOpen}
        milestone={editingMilestone}
        onClose={() => {
          setMilestoneModalOpen(false);
          setEditingMilestone(null);
        }}
      />
      <AssignRunModal
        visible={assignRunItem !== null}
        item={assignRunItem}
        onClose={() => setAssignRunItem(null)}
      />
    </>
  );

  if (isDesktop) {
    return (
      <View style={{ flex: 1, backgroundColor: colors.canvas }}>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.sm,
            backgroundColor: colors.surface,
            borderBottomWidth: 1,
            borderBottomColor: colors.border,
            gap: spacing.md,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md }}>
            {modeSwitcher}
            <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
              {`${projectItems.length} item${projectItems.length === 1 ? '' : 's'} in ${activeProjectSlug || 'workspace'}`}
            </Text>
          </View>
          {viewMode !== 'tasks' && viewMode !== 'goals' ? newTaskButton : null}
        </View>
        {viewMode === 'tasks' ? (
          <TasksView
            projectItems={projectItems}
            milestoneById={milestoneById}
            subtaskCountByParent={subtaskCountByParent}
            canWrite={canWrite}
            onNewTask={() => openNewTask(null)}
            onAssignRun={(item) => setAssignRunItem(item)}
          />
        ) : viewMode === 'milestones' ? (
          <RoadmapView
            projectItems={projectItems}
            onNewMilestone={openNewMilestone}
            onEditMilestone={openEditMilestone}
            onAddTaskToMilestone={(milestoneId) => openNewTask(milestoneId)}
          />
        ) : viewMode === 'goals' ? (
          <GoalsView
            projectSlug={activeProjectSlug ?? ''}
            canWrite={canWrite}
            resetNonce={goalsResetNonce}
          />
        ) : (
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator
          style={{ flex: 1 }}
          contentContainerStyle={{
            padding: spacing.lg,
            paddingRight: spacing.xl,
            gap: spacing.md,
            alignItems: 'flex-start',
            minWidth: '100%',
          }}
        >
          {DESKTOP_KANBAN_COLUMNS.map((col) => {
            const colItems = projectItems.filter((i) => i.status === col.status);
            const isEmpty = colItems.length === 0;
            return (
              <View
                key={col.status}
                style={{
                  width: isEmpty ? 168 : 300,
                  backgroundColor: colors.surfaceMuted,
                  borderRadius: radius.lg,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                  padding: spacing.md,
                  gap: spacing.sm,
                  maxHeight: '100%',
                  opacity: isEmpty ? 0.72 : 1,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    paddingHorizontal: spacing.xs,
                    paddingBottom: spacing.xs,
                  }}
                >
                  <Text style={[typography.sectionTitle, { color: colors.textSecondary }]}>
                    {col.label}
                  </Text>
                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                    {colItems.length}
                  </Text>
                </View>
                <ScrollView contentContainerStyle={{ gap: spacing.sm, paddingBottom: spacing.sm }}>
                  {isEmpty ? (
                    <Text style={[typography.caption, { color: colors.textMuted, padding: spacing.xs }]}>
                      Empty
                    </Text>
                  ) : (
                    colItems.map(renderWorkCard)
                  )}
                </ScrollView>
              </View>
            );
          })}
        </ScrollView>
        )}
        {modals}
      </View>
    );
  }

  // Mobile: Tasks | Board | Milestones switcher (full-width row; New Task lives in the row below on Tasks)
  const activeDef = BOARD_SEGMENTS.find((s) => s.key === selectedSegment) ?? BOARD_SEGMENTS[0];
  const segmentItems = projectItems.filter((i) => activeDef.statuses.includes(i.status));

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: viewMode === 'tasks' ? 0 : 1,
          borderBottomColor: colors.border,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            paddingHorizontal: spacing.lg,
            paddingTop: spacing.sm,
            paddingBottom: viewMode === 'board' ? 0 : viewMode === 'tasks' ? 0 : spacing.sm,
          }}
        >
          {modeSwitcher}
        </View>
        {viewMode === 'board' ? (
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          contentContainerStyle={{
            paddingHorizontal: spacing.lg,
            paddingRight: 20,
            paddingVertical: spacing.sm,
            gap: spacing.sm,
          }}
        >
          {BOARD_SEGMENTS.map((seg) => {
            const count = projectItems.filter((i) => seg.statuses.includes(i.status)).length;
            const active = seg.key === activeDef.key;
            return (
              <Pressable
                key={seg.key}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                onPress={() => setManualSegment(seg.key)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.full,
                  flexShrink: 0,
                  backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : colors.border,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text
                  style={[
                    typography.subhead,
                    {
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '600' : '500',
                    },
                  ]}
                >
                  {seg.label}
                </Text>
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    { color: active ? colors.accent : colors.textMuted, fontWeight: '600' },
                  ]}
                >
                  {count}
                </Text>
              </Pressable>
            );
          })}
        </ScrollView>
        ) : null}
      </View>

      {viewMode === 'tasks' ? (
        <TasksView
          projectItems={projectItems}
          milestoneById={milestoneById}
          subtaskCountByParent={subtaskCountByParent}
          canWrite={canWrite}
          onNewTask={() => openNewTask(null)}
          onAssignRun={(item) => setAssignRunItem(item)}
        />
      ) : viewMode === 'milestones' ? (
        <RoadmapView
          projectItems={projectItems}
          onNewMilestone={openNewMilestone}
          onEditMilestone={openEditMilestone}
          onAddTaskToMilestone={(milestoneId) => openNewTask(milestoneId)}
        />
      ) : viewMode === 'goals' ? (
        <GoalsView
          projectSlug={activeProjectSlug ?? ''}
          canWrite={canWrite}
          resetNonce={goalsResetNonce}
        />
      ) : (
      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={loading}
        onRefresh={() => refreshAll()}
        contentContainerStyle={{
          padding: spacing.lg,
          paddingBottom: spacing.xxl + 24,
          gap: spacing.sm,
        }}
      >
        {segmentItems.length === 0 ? (
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.lg,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              padding: spacing.xxl,
              alignItems: 'center',
              gap: spacing.sm,
            }}
          >
            <Icon name="board" size={28} color={colors.textMuted} />
            <Text style={[typography.headline, { color: colors.text }]}>
              {`Nothing in ${activeDef.label}`}
            </Text>
            <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
              Switch status segments above or tap New Task to create one.
            </Text>
          </View>
        ) : (
          segmentItems.map(renderWorkCard)
        )}
      </BridgeRefreshScrollView>
      )}

      {modals}
    </View>
  );
}
