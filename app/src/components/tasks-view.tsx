import { useRouter } from 'expo-router';
import React, { useMemo, useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';

import { ActiveRunPill } from '@/components/active-run-pill';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { formatRelativeTime, formatStatusLabel, PRIORITY_ORDER } from '@/lib/format';
import { isRunActiveState } from '@/lib/run-lifecycle';
import { matchRunsForItem } from '@/lib/run-summary';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ItemKind, ItemStatus, Milestone, WorkItem } from '@/types/bridge';

type TaskStatusFilter =
  | 'open'
  | 'all'
  | 'in_progress'
  | 'in_review'
  | 'changes_requested'
  | 'approved'
  | 'ready'
  | 'backlog'
  | 'blocked'
  | 'done';

type TaskSortMode = 'priority' | 'updated' | 'status';
type TaskKindFilter = 'all' | ItemKind;

const STATUS_FILTER_OPTIONS: { key: TaskStatusFilter; label: string }[] = [
  { key: 'open', label: 'Open' },
  { key: 'all', label: 'All' },
  { key: 'in_progress', label: 'Active' },
  { key: 'in_review', label: 'In Review' },
  { key: 'changes_requested', label: 'Changes' },
  { key: 'approved', label: 'Approved' },
  { key: 'ready', label: 'Ready' },
  { key: 'backlog', label: 'Backlog' },
  { key: 'blocked', label: 'Blocked' },
  { key: 'done', label: 'Done' },
];

const STATUS_SORT_ORDER: Record<ItemStatus, number> = {
  blocked: 0,
  changes_requested: 1,
  in_progress: 2,
  in_review: 3,
  approved: 4,
  ready: 5,
  backlog: 6,
  merged: 7,
  closed: 8,
};

const KIND_CYCLE: TaskKindFilter[] = ['all', 'task', 'bug', 'pr', 'design', 'discussion'];
const SORT_CYCLE: TaskSortMode[] = ['priority', 'updated', 'status'];

function isDoneStatus(status: ItemStatus): boolean {
  return status === 'merged' || status === 'closed';
}

function matchesStatusFilter(status: ItemStatus, filter: TaskStatusFilter): boolean {
  switch (filter) {
    case 'open':
      return !isDoneStatus(status);
    case 'all':
      return true;
    case 'done':
      return isDoneStatus(status);
    default:
      return status === filter;
  }
}

function statusTone(status: ItemStatus): BadgeTone {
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
    case 'backlog':
    case 'closed':
    default:
      return 'neutral';
  }
}

function priorityTone(priority: WorkItem['priority']): BadgeTone {
  if (priority === 'P0') return 'danger';
  if (priority === 'P1') return 'warning';
  return 'muted';
}

function kindLabel(filter: TaskKindFilter): string {
  switch (filter) {
    case 'all':
      return 'All types';
    case 'pr':
      return 'PRs';
    case 'task':
      return 'Tasks';
    case 'bug':
      return 'Bugs';
    case 'design':
      return 'Designs';
    case 'discussion':
      return 'Discussions';
  }
}

function sortLabel(mode: TaskSortMode): string {
  switch (mode) {
    case 'priority':
      return 'Priority';
    case 'updated':
      return 'Updated';
    case 'status':
      return 'Status';
  }
}

export function TasksView({
  projectItems,
  milestoneById,
  subtaskCountByParent,
  canWrite,
  onNewTask,
  onAssignRun,
}: {
  projectItems: WorkItem[];
  milestoneById: Map<string, Milestone>;
  subtaskCountByParent: Record<string, number>;
  canWrite: boolean;
  onNewTask: () => void;
  onAssignRun: (item: WorkItem) => void;
}) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const { agents, activeRuns, openRunInspector, loading, refreshAll } = useBridgeStore();

  const [query, setQuery] = useState('');
  const [statusFilter, setStatusFilter] = useState<TaskStatusFilter>('open');
  const [kindFilter, setKindFilter] = useState<TaskKindFilter>('all');
  const [sortMode, setSortMode] = useState<TaskSortMode>('priority');

  const agentById = useMemo(() => {
    const map = new Map<string, (typeof agents)[number]>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a);
    }
    return map;
  }, [agents]);

  // Items matched by search query + kind filter (used to compute live status filter counts).
  const queryMatchedItems = useMemo(() => {
    const q = query.trim().toLowerCase();
    return projectItems.filter((item) => {
      if (kindFilter !== 'all' && item.kind !== kindFilter) {
        return false;
      }
      if (!q) return true;
      const msTitle = item.milestone_id ? milestoneById.get(item.milestone_id)?.title ?? '' : '';
      const haystack = [
        item.title,
        item.description,
        item.id,
        item.external_id ?? '',
        item.pr_number ? `#${item.pr_number} pr ${item.pr_number}` : '',
        item.branch ?? '',
        item.author_id,
        item.assignee_id ?? '',
        item.kind,
        item.status,
        formatStatusLabel(item.status),
        item.priority,
        msTitle,
      ]
        .join(' ')
        .toLowerCase();
      return haystack.includes(q);
    });
  }, [kindFilter, milestoneById, projectItems, query]);

  const countsByFilter = useMemo(() => {
    const counts: Record<TaskStatusFilter, number> = {
      open: 0,
      all: queryMatchedItems.length,
      in_progress: 0,
      in_review: 0,
      changes_requested: 0,
      approved: 0,
      ready: 0,
      backlog: 0,
      blocked: 0,
      done: 0,
    };
    for (const item of queryMatchedItems) {
      if (isDoneStatus(item.status)) {
        counts.done += 1;
      } else {
        counts.open += 1;
        if (item.status in counts) {
          counts[item.status as TaskStatusFilter] += 1;
        }
      }
    }
    return counts;
  }, [queryMatchedItems]);

  const visibleItems = useMemo(() => {
    const filtered = queryMatchedItems.filter((item) =>
      matchesStatusFilter(item.status, statusFilter),
    );
    return filtered.sort((a, b) => {
      if (sortMode === 'updated') {
        return b.updated_at.localeCompare(a.updated_at);
      }
      if (sortMode === 'status') {
        const sa = STATUS_SORT_ORDER[a.status] ?? 9;
        const sb = STATUS_SORT_ORDER[b.status] ?? 9;
        if (sa !== sb) return sa - sb;
        const pa = PRIORITY_ORDER[a.priority] ?? 9;
        const pb = PRIORITY_ORDER[b.priority] ?? 9;
        if (pa !== pb) return pa - pb;
        return b.updated_at.localeCompare(a.updated_at);
      }
      // Default: open before done when viewing All, then priority, then recently updated.
      const ad = isDoneStatus(a.status) ? 1 : 0;
      const bd = isDoneStatus(b.status) ? 1 : 0;
      if (ad !== bd) return ad - bd;
      const pa = PRIORITY_ORDER[a.priority] ?? 9;
      const pb = PRIORITY_ORDER[b.priority] ?? 9;
      if (pa !== pb) return pa - pb;
      return b.updated_at.localeCompare(a.updated_at);
    });
  }, [queryMatchedItems, sortMode, statusFilter]);

  const cycleKind = () => {
    const idx = KIND_CYCLE.indexOf(kindFilter);
    setKindFilter(KIND_CYCLE[(idx + 1) % KIND_CYCLE.length]!);
  };

  const cycleSort = () => {
    const idx = SORT_CYCLE.indexOf(sortMode);
    setSortMode(SORT_CYCLE[(idx + 1) % SORT_CYCLE.length]!);
  };

  const hasActiveFilters = Boolean(query.trim()) || statusFilter !== 'open' || kindFilter !== 'all';

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Action & Search Row directly below the Tasks | Board | Milestones switcher */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          paddingTop: spacing.sm,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
            paddingHorizontal: spacing.lg,
          }}
        >
          <View
            style={{
              flex: 1,
              minWidth: 0,
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs + 2,
              backgroundColor: colors.canvas,
              borderRadius: radius.full,
              borderWidth: 1,
              borderColor: query.trim() ? colors.accentBorder : colors.border,
              paddingLeft: spacing.md,
              paddingRight: spacing.xs + 2,
              minHeight: 38,
            }}
          >
            <Icon name="search" size={15} color={colors.textMuted} />
            <BridgeTextInput
              value={query}
              onChangeText={setQuery}
              placeholder="Search tasks, PRs, milestones…"
              placeholderTextColor={colors.textMuted}
              autoCorrect={false}
              autoCapitalize="none"
              returnKeyType="search"
              style={{
                flex: 1,
                alignSelf: 'stretch',
                color: colors.text,
                fontSize: 14,
                paddingVertical: 0,
              }}
            />
            {query ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Clear task search"
                onPress={() => setQuery('')}
                style={{
                  width: 28,
                  height: 28,
                  borderRadius: 14,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            ) : null}
          </View>

          {canWrite ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="New Task"
              onPress={onNewTask}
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
                New Task
              </Text>
            </Pressable>
          ) : null}
        </View>

        {/* Scrollable State Filter Chips */}
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          contentContainerStyle={{
            paddingHorizontal: spacing.lg,
            paddingTop: spacing.sm,
            paddingBottom: spacing.sm,
            gap: spacing.xs + 2,
          }}
        >
          {STATUS_FILTER_OPTIONS.map((opt) => {
            const count = countsByFilter[opt.key];
            const active = statusFilter === opt.key;
            // Keep zero-count specific states hidden unless active so the strip stays crisp.
            if (
              !active &&
              count === 0 &&
              opt.key !== 'open' &&
              opt.key !== 'all' &&
              opt.key !== 'done'
            ) {
              return null;
            }
            return (
              <Pressable
                key={opt.key}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                onPress={() => setStatusFilter(opt.key)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  minHeight: 32,
                  paddingHorizontal: spacing.sm + 4,
                  borderRadius: radius.full,
                  backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : colors.border,
                  opacity: pressed ? 0.78 : 1,
                  flexShrink: 0,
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
                  {opt.label}
                </Text>
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    {
                      color: active ? colors.accent : colors.textMuted,
                      fontWeight: '600',
                    },
                  ]}
                >
                  {count}
                </Text>
              </Pressable>
            );
          })}
        </ScrollView>
      </View>

      {/* Scrollable All-Tasks List */}
      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={loading}
        onRefresh={() => refreshAll()}
        contentContainerStyle={{
          padding: spacing.lg,
          paddingBottom: spacing.xxl + 32,
          gap: spacing.sm,
          maxWidth: 980,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        {/* Summary + Kind & Sort Controls */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
            paddingHorizontal: 2,
          }}
        >
          <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
            {`${visibleItems.length} shown · ${countsByFilter.open} open · ${countsByFilter.done} done`}
          </Text>

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Filter type: ${kindLabel(kindFilter)}`}
              onPress={cycleKind}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm,
                paddingVertical: 4,
                borderRadius: radius.full,
                backgroundColor: kindFilter !== 'all' ? colors.accentSoft : colors.surface,
                borderWidth: 1,
                borderColor: kindFilter !== 'all' ? colors.accentBorder : colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Text
                style={[
                  typography.caption,
                  {
                    color: kindFilter !== 'all' ? colors.accent : colors.textSecondary,
                    fontWeight: '600',
                  },
                ]}
              >
                {kindLabel(kindFilter)}
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Sort by ${sortLabel(sortMode)}`}
              onPress={cycleSort}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm,
                paddingVertical: 4,
                borderRadius: radius.full,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.textMuted }]}>Sort:</Text>
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                {sortLabel(sortMode)}
              </Text>
            </Pressable>
          </View>
        </View>

        {visibleItems.length === 0 ? (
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
            <Icon name="search" size={26} color={colors.textMuted} />
            <Text style={[typography.headline, { color: colors.text }]}>
              {query.trim() ? 'No matching tasks' : 'No tasks in this view'}
            </Text>
            <Text
              style={[
                typography.subhead,
                { color: colors.textMuted, textAlign: 'center', maxWidth: 340 },
              ]}
            >
              {query.trim()
                ? `Nothing matched "${query.trim()}". Try clearing filters or switching to All.`
                : 'Switch state filters above or create a new task.'}
            </Text>
            {hasActiveFilters ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  setQuery('');
                  setStatusFilter('all');
                  setKindFilter('all');
                }}
                style={({ pressed }) => ({
                  marginTop: spacing.xs,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 8,
                  borderRadius: radius.full,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: pressed ? 0.8 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Show all tasks
                </Text>
              </Pressable>
            ) : null}
          </View>
        ) : (
          visibleItems.map((item) => {
            const done = isDoneStatus(item.status);
            const ownerId = item.assignee_id || item.author_id;
            const owner = ownerId ? agentById.get(ownerId.toLowerCase()) : undefined;
            const milestone = item.milestone_id ? milestoneById.get(item.milestone_id) : undefined;
            const acTotal = item.acceptance_criteria?.length ?? 0;
            const acDone = item.acceptance_criteria?.filter((c) => c.done).length ?? 0;
            const subtasks = subtaskCountByParent[item.id] ?? 0;
            const liveRuns = matchRunsForItem(item, activeRuns).filter((r) =>
              isRunActiveState(r.state),
            );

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
                  borderColor: liveRuns.length > 0 ? colors.accentBorder : colors.border,
                  padding: spacing.md,
                  gap: spacing.xs + 2,
                  opacity: pressed ? 0.84 : done ? 0.82 : 1,
                })}
              >
                {/* Top Badges Row */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: 6,
                  }}
                >
                  <Badge label={item.priority} tone={priorityTone(item.priority)} mono />
                  <Badge
                    label={formatStatusLabel(item.status)}
                    tone={statusTone(item.status)}
                    icon={item.status === 'merged' || item.status === 'approved' ? 'check' : undefined}
                  />
                  {item.pr_number ? (
                    <Badge
                      label={`#${item.pr_number}`}
                      tone="accent"
                      icon="code-branch"
                      mono
                    />
                  ) : (
                    <Badge label={item.kind} tone="neutral" />
                  )}
                  {milestone ? (
                    <Badge label={milestone.title} tone="muted" icon="sparkles" />
                  ) : null}
                  {liveRuns.map((run) => (
                    <ActiveRunPill
                      key={run.id}
                      run={run}
                      onPress={() => openRunInspector(run.id)}
                    />
                  ))}
                </View>

                {/* Title */}
                <Text
                  numberOfLines={2}
                  style={[
                    typography.headline,
                    {
                      color: done ? colors.textSecondary : colors.text,
                      textDecorationLine: done ? 'line-through' : 'none',
                    },
                  ]}
                >
                  {item.title}
                </Text>

                {/* Secondary Metadata & Quick Action Row */}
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
                      gap: 6,
                      flexWrap: 'wrap',
                      flex: 1,
                      minWidth: 0,
                    }}
                  >
                    <Avatar
                      name={owner?.display_name || ownerId || 'Unclaimed'}
                      agentId={owner?.agent_id ?? ownerId}
                      avatarUrl={owner?.avatar_url}
                      size={20}
                    />
                    <Text
                      numberOfLines={1}
                      style={[typography.caption, { color: colors.textSecondary, flexShrink: 1 }]}
                    >
                      {item.assignee_id
                        ? owner?.display_name || item.assignee_id
                        : `Unclaimed · ${owner?.display_name || item.author_id}`}
                    </Text>
                    {acTotal > 0 ? (
                      <Badge
                        label={`${acDone}/${acTotal} AC`}
                        tone={acDone === acTotal ? 'success' : 'neutral'}
                        mono
                      />
                    ) : null}
                    {subtasks > 0 ? (
                      <Badge
                        label={`${subtasks} subtask${subtasks === 1 ? '' : 's'}`}
                        tone="muted"
                      />
                    ) : null}
                  </View>

                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
                    {canWrite && !done && !item.external_readonly ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Run ${item.title}`}
                        onPress={(e) => {
                          e.stopPropagation();
                          onAssignRun(item);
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
                        <Text
                          style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}
                        >
                          Run
                        </Text>
                      </Pressable>
                    ) : null}
                    <Text
                      style={[
                        typography.caption,
                        typography.tabular,
                        { color: colors.textMuted },
                      ]}
                    >
                      {formatRelativeTime(item.updated_at)}
                    </Text>
                  </View>
                </View>
              </Pressable>
            );
          })
        )}
      </BridgeRefreshScrollView>
    </View>
  );
}
