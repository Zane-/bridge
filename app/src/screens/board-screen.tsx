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

import { AssignRunModal } from '@/components/assign-run-modal';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { CreateTaskModal } from '@/components/create-task-modal';
import { Icon } from '@/components/icon';
import {
  BOARD_SEGMENTS,
  DESKTOP_KANBAN_COLUMNS,
  formatDurationRemaining,
  formatRelativeTime,
  formatStatusLabel,
  PRIORITY_ORDER,
} from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';
import type { SessionRoute, WorkItem } from '@/types/bridge';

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
  const { items, agents, caller, sessionRoutes, activeProjectSlug, loading, refreshAll } =
    useBridgeStore();

  const [manualSegment, setManualSegment] = useState<string | null>(null);
  const [createOpen, setCreateOpen] = useState(false);
  const [assignRunItem, setAssignRunItem] = useState<WorkItem | null>(null);

  useEffect(() => {
    setManualSegment(null);
  }, [activeProjectSlug]);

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
    const itemRoutes = routesByItemId.get(item.id) ?? [];
    const canDispatchRun =
      canWrite && item.status !== 'merged' && item.status !== 'closed';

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
          borderColor: colors.border,
          padding: spacing.md,
          gap: spacing.sm,
          opacity: pressed ? 0.78 : 1,
        })}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.xs,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
            <Badge label={item.priority} tone={priorityTone(item.priority)} mono />
            {item.pr_number ? (
              <Badge label={`#${item.pr_number}`} tone="accent" icon="code-branch" mono />
            ) : item.external_id ? (
              <Badge label={item.external_id} tone="neutral" mono />
            ) : (
              <Badge label={item.kind} tone="muted" />
            )}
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

        {/* Active Scoped Runs on this item */}
        {itemRoutes.length > 0 ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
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

  const newTaskButton = canWrite ? (
    <Pressable
      accessibilityRole="button"
      onPress={() => setCreateOpen(true)}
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
          }}
        >
          <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
            {`${projectItems.length} item${projectItems.length === 1 ? '' : 's'} in ${activeProjectSlug || 'workspace'}`}
          </Text>
          {newTaskButton}
        </View>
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
        <CreateTaskModal
          visible={createOpen}
          onClose={() => setCreateOpen(false)}
          onCreated={(item) => router.push(`/item/${encodeURIComponent(item.id)}`)}
        />
        <AssignRunModal
          visible={assignRunItem !== null}
          item={assignRunItem}
          onClose={() => setAssignRunItem(null)}
        />
      </View>
    );
  }

  // Mobile: Segmented status bar + New Task pill + clean full-width cards
  const activeDef = BOARD_SEGMENTS.find((s) => s.key === selectedSegment) ?? BOARD_SEGMENTS[0];
  const segmentItems = projectItems.filter((i) => activeDef.statuses.includes(i.status));

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.lg,
            paddingTop: spacing.sm,
          }}
        >
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            {`${projectItems.length} ITEMS`}
          </Text>
          {newTaskButton}
        </View>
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
      </View>

      <ScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshControl={
          <RefreshControl
            refreshing={loading}
            onRefresh={() => void refreshAll()}
            tintColor={colors.accent}
          />
        }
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
      </ScrollView>

      <CreateTaskModal
        visible={createOpen}
        onClose={() => setCreateOpen(false)}
        onCreated={(item) => router.push(`/item/${encodeURIComponent(item.id)}`)}
      />
      <AssignRunModal
        visible={assignRunItem !== null}
        item={assignRunItem}
        onClose={() => setAssignRunItem(null)}
      />
    </View>
  );
}
