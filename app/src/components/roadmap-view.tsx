import { useRouter } from 'expo-router';
import React, { useMemo, useState } from 'react';
import {
  Pressable,
  Text,
  View,
} from 'react-native';

import { ActiveRunPill } from '@/components/active-run-pill';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import type { BridgeFilterSection } from '@/components/bridge-filter-dropdown';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { Icon } from '@/components/icon';
import { ListFilterHeader } from '@/components/list-filter-header';
import { StalledItemsPanel } from '@/components/stalled-items-panel';
import { formatStatusLabel, PRIORITY_ORDER } from '@/lib/format';
import { isRunActiveState } from '@/lib/run-lifecycle';
import { matchRunsForItem } from '@/lib/run-summary';
import {
  filterStalledItems,
  formatStalledBadgeLabel,
  groupStalledItemsByMilestone,
} from '@/lib/stalled-items';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Milestone, MilestoneStatus, StalledItem, WorkItem } from '@/types/bridge';

function milestoneStatusTone(status: MilestoneStatus): BadgeTone {
  switch (status) {
    case 'active':
      return 'accent';
    case 'completed':
      return 'success';
    case 'archived':
      return 'muted';
    case 'planned':
    default:
      return 'neutral';
  }
}

function milestoneStatusLabel(status: MilestoneStatus): string {
  switch (status) {
    case 'active':
      return 'Active';
    case 'completed':
      return 'Completed';
    case 'archived':
      return 'Archived';
    case 'planned':
    default:
      return 'Planned';
  }
}

function itemStatusTone(status: WorkItem['status']): BadgeTone {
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

function isDoneStatus(status: WorkItem['status']): boolean {
  return status === 'merged' || status === 'closed';
}

function formatTargetDate(dateStr?: string | null): { label: string; overdue: boolean } | null {
  if (!dateStr) return null;
  const trimmed = dateStr.trim();
  if (!/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) return { label: trimmed, overdue: false };
  const [y, m, d] = trimmed.split('-').map(Number);
  const dt = new Date(Date.UTC(y, m - 1, d));
  const label = dt.toLocaleDateString(undefined, {
    month: 'short',
    day: 'numeric',
    year: y === new Date().getUTCFullYear() ? undefined : 'numeric',
    timeZone: 'UTC',
  });
  const now = new Date();
  const todayStr = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')}`;
  return { label, overdue: trimmed < todayStr };
}

export function RoadmapView({
  projectItems,
  stalledItems = [],
  onRefreshStalled,
  onNewMilestone,
  onEditMilestone,
  onAddTaskToMilestone,
}: {
  projectItems: WorkItem[];
  stalledItems?: StalledItem[];
  onRefreshStalled?: () => Promise<void> | void;
  onNewMilestone: () => void;
  onEditMilestone: (milestone: Milestone) => void;
  onAddTaskToMilestone: (milestoneId: string) => void;
}) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const {
    milestones,
    agents,
    activeRuns,
    openRunInspector,
    caller,
    activeProjectSlug,
    loading,
    refreshAll,
    updateItem,
    showToast,
  } = useBridgeStore();

  const [query, setQuery] = useState('');
  const [statusFilters, setStatusFilters] = useState<string[]>(['open']);
  const [showDoneUnscheduled, setShowDoneUnscheduled] = useState(false);
  const [collapsedById, setCollapsedById] = useState<Record<string, boolean>>({});
  const [schedulingItemId, setSchedulingItemId] = useState<string | null>(null);
  const [busyItemId, setBusyItemId] = useState<string | null>(null);

  const canWrite = caller?.role !== 'read_only';

  const projectMilestones = useMemo(() => {
    return milestones.filter(
      (m) => !activeProjectSlug || m.project_slug === activeProjectSlug,
    );
  }, [milestones, activeProjectSlug]);

  const itemStatusById = useMemo(() => {
    const map = new Map<string, WorkItem['status']>();
    for (const item of projectItems) map.set(item.id, item.status);
    return map;
  }, [projectItems]);

  const itemsByMilestone = useMemo(() => {
    const map = new Map<string, WorkItem[]>();
    for (const item of projectItems) {
      if (!item.milestone_id) continue;
      const list = map.get(item.milestone_id);
      if (list) list.push(item);
      else map.set(item.milestone_id, [item]);
    }
    for (const list of map.values()) {
      list.sort((a, b) => {
        const ad = isDoneStatus(a.status) ? 1 : 0;
        const bd = isDoneStatus(b.status) ? 1 : 0;
        if (ad !== bd) return ad - bd;
        const pa = PRIORITY_ORDER[a.priority] ?? 9;
        const pb = PRIORITY_ORDER[b.priority] ?? 9;
        if (pa !== pb) return pa - pb;
        return b.updated_at.localeCompare(a.updated_at);
      });
    }
    return map;
  }, [projectItems]);

  const trimmedQuery = query.trim().toLowerCase();

  const projectStalledItems = useMemo(
    () => filterStalledItems(stalledItems, { projectSlug: activeProjectSlug }),
    [stalledItems, activeProjectSlug],
  );

  const stalledGroups = useMemo(
    () => groupStalledItemsByMilestone(projectStalledItems),
    [projectStalledItems],
  );

  const visibleStalledItems = useMemo(
    () => (trimmedQuery ? filterStalledItems(projectStalledItems, { query: trimmedQuery }) : projectStalledItems),
    [projectStalledItems, trimmedQuery],
  );

  const queryMatchedMilestones = useMemo(() => {
    if (!trimmedQuery) return projectMilestones;
    return projectMilestones.filter((m) => {
      if (
        m.title.toLowerCase().includes(trimmedQuery) ||
        (m.description ?? '').toLowerCase().includes(trimmedQuery) ||
        m.status.toLowerCase().includes(trimmedQuery)
      ) {
        return true;
      }
      const scheduled = itemsByMilestone.get(m.id) ?? [];
      return scheduled.some(
        (it) =>
          it.title.toLowerCase().includes(trimmedQuery) ||
          (it.pr_number ? `#${it.pr_number}`.includes(trimmedQuery) : false),
      );
    });
  }, [itemsByMilestone, projectMilestones, trimmedQuery]);

  const milestoneCounts = useMemo(() => {
    let open = 0;
    let active = 0;
    let planned = 0;
    let completed = 0;
    let archived = 0;
    for (const m of queryMatchedMilestones) {
      if (m.status !== 'archived') open += 1;
      if (m.status === 'active') active += 1;
      else if (m.status === 'planned') planned += 1;
      else if (m.status === 'completed') completed += 1;
      else if (m.status === 'archived') archived += 1;
    }
    return { open, all: queryMatchedMilestones.length, active, planned, completed, archived };
  }, [queryMatchedMilestones]);

  const visibleMilestones = useMemo(() => {
    if (statusFilters.includes('all') || statusFilters.length === 0) {
      return queryMatchedMilestones;
    }
    if (statusFilters.includes('open')) {
      return queryMatchedMilestones.filter((m) => m.status !== 'archived');
    }
    return queryMatchedMilestones.filter((m) => statusFilters.includes(m.status));
  }, [queryMatchedMilestones, statusFilters]);

  const unscheduledItems = useMemo(() => {
    const all = projectItems.filter((i) => !i.milestone_id);
    const base = showDoneUnscheduled ? all : all.filter((i) => !isDoneStatus(i.status));
    if (!trimmedQuery) return base;
    return base.filter(
      (i) =>
        i.title.toLowerCase().includes(trimmedQuery) ||
        (i.pr_number ? `#${i.pr_number}`.includes(trimmedQuery) : false),
    );
  }, [projectItems, showDoneUnscheduled, trimmedQuery]);

  const totalUnscheduledDone = useMemo(
    () => projectItems.filter((i) => !i.milestone_id && isDoneStatus(i.status)).length,
    [projectItems],
  );

  const summary = useMemo(() => {
    let activeCount = 0;
    let total = 0;
    let done = 0;
    let blocked = 0;
    for (const m of visibleMilestones) {
      if (m.status === 'active') activeCount += 1;
      total += m.counts.total;
      done += m.counts.done;
      blocked += m.counts.blocked;
    }
    return { activeCount, total, done, blocked };
  }, [visibleMilestones]);

  const milestoneFilterSections = useMemo<BridgeFilterSection[]>(
    () => [
      {
        id: 'status',
        label: 'Status',
        multi: true,
        selected: statusFilters,
        defaultValue: ['open'],
        catchAllIds: ['open', 'all'],
        onChange: setStatusFilters,
        options: [
          { id: 'open', label: 'Current', count: milestoneCounts.open, icon: 'layers', tone: 'neutral' },
          { id: 'all', label: 'All (incl. Archived)', count: milestoneCounts.all, icon: 'sparkles', tone: 'neutral' },
          { id: 'active', label: 'Active', count: milestoneCounts.active, icon: 'now', tone: 'accent' },
          { id: 'planned', label: 'Planned', count: milestoneCounts.planned, icon: 'clock', tone: 'neutral' },
          { id: 'completed', label: 'Completed', count: milestoneCounts.completed, icon: 'check-circle', tone: 'success' },
          { id: 'archived', label: 'Archived', count: milestoneCounts.archived, icon: 'archive', tone: 'warning' },
        ],
      },
    ],
    [milestoneCounts, statusFilters],
  );

  const hasActiveFilter =
    Boolean(trimmedQuery) || !(statusFilters.length === 1 && statusFilters[0] === 'open');

  const findAgent = (id?: string | null) =>
    id ? agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()) : undefined;

  const isCollapsed = (m: Milestone): boolean => {
    if (m.id in collapsedById) return collapsedById[m.id];
    return m.status === 'completed' || m.status === 'archived';
  };

  const toggleCollapsed = (m: Milestone) => {
    setCollapsedById((prev) => ({ ...prev, [m.id]: !isCollapsed(m) }));
  };

  const handleAssignMilestone = async (item: WorkItem, targetMilestoneId: string | null) => {
    if (!canWrite || item.external_readonly || busyItemId) return;
    setBusyItemId(item.id);
    try {
      if (targetMilestoneId) {
        await updateItem(item.id, { milestone_id: targetMilestoneId });
        const target = projectMilestones.find((m) => m.id === targetMilestoneId);
        showToast(
          target ? `Scheduled under ${target.title}` : 'Scheduled item',
          'success',
        );
      } else {
        await updateItem(item.id, { clear_milestone: true });
        showToast('Moved item to Unscheduled', 'info');
      }
      setSchedulingItemId(null);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update schedule', 'danger');
    } finally {
      setBusyItemId(null);
    }
  };

  const renderItemRow = (item: WorkItem, currentMilestoneId: string | null) => {
    const ownerId = item.assignee_id || item.author_id;
    const owner = findAgent(ownerId);
    const openBlockers = (item.blocked_by ?? []).filter((bid) => {
      const st = itemStatusById.get(bid);
      return st ? !isDoneStatus(st) : false;
    }).length;
    const done = isDoneStatus(item.status);
    const pickerOpen = schedulingItemId === item.id;
    const editable = canWrite && !item.external_readonly;
    const itemLiveRuns = matchRunsForItem(item, activeRuns).filter((r) =>
      isRunActiveState(r.state),
    );

    return (
      <View
        key={item.id}
        style={{
          backgroundColor: colors.canvas,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: itemLiveRuns.length > 0 ? colors.accentBorder : colors.borderSubtle,
          overflow: 'hidden',
        }}
      >
        <Pressable
          accessibilityRole="button"
          onPress={() => router.push(`/item/${encodeURIComponent(item.id)}`)}
          style={({ pressed }) => ({
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm + 2,
            gap: 6,
            opacity: pressed ? 0.78 : done ? 0.68 : 1,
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
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                flexWrap: 'wrap',
                flex: 1,
              }}
            >
              <Badge label={item.priority} tone={priorityTone(item.priority)} mono />
              <Badge label={formatStatusLabel(item.status)} tone={itemStatusTone(item.status)} />
              {item.pr_number ? (
                <Badge label={`#${item.pr_number}`} tone="accent" icon="code-branch" mono />
              ) : null}
              {!done && (item.status === 'blocked' || openBlockers > 0) ? (
                <Badge
                  label={openBlockers > 0 ? `${openBlockers} blocked` : 'Blocked'}
                  tone="danger"
                  icon="alert"
                />
              ) : null}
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
            </View>
            {editable && projectMilestones.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={currentMilestoneId ? 'Move milestone' : 'Schedule to milestone'}
                onPress={(e) => {
                  e.stopPropagation();
                  setSchedulingItemId((prev) => (prev === item.id ? null : item.id));
                }}
                style={({ pressed }) => ({
                  paddingHorizontal: 8,
                  paddingVertical: 4,
                  borderRadius: radius.sm,
                  backgroundColor: pickerOpen ? colors.accentSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: pickerOpen ? colors.accentBorder : colors.border,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Text
                  style={[
                    typography.caption,
                    {
                      color: pickerOpen ? colors.accent : colors.textSecondary,
                      fontWeight: '600',
                    },
                  ]}
                >
                  {currentMilestoneId ? 'Move' : 'Schedule'}
                </Text>
              </Pressable>
            ) : null}
          </View>

          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
            }}
          >
            <Text
              numberOfLines={2}
              style={[
                typography.subhead,
                {
                  color: colors.text,
                  fontWeight: '600',
                  flex: 1,
                  textDecorationLine: done ? 'line-through' : 'none',
                },
              ]}
            >
              {item.title}
            </Text>
            {ownerId ? (
              <Avatar
                name={owner?.display_name || ownerId}
                agentId={ownerId}
                avatarUrl={owner?.avatar_url}
                size={20}
              />
            ) : null}
          </View>
        </Pressable>

        {pickerOpen ? (
          <View
            style={{
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
              backgroundColor: colors.surfaceMuted,
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm,
              gap: 6,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              ASSIGN TO MILESTONE
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {projectMilestones
                .filter((m) => m.status !== 'archived' || m.id === currentMilestoneId)
                .map((m) => {
                  const selected = m.id === currentMilestoneId;
                  return (
                    <Pressable
                      key={m.id}
                      disabled={selected || busyItemId === item.id}
                      onPress={() => void handleAssignMilestone(item, m.id)}
                      style={({ pressed }) => ({
                        paddingHorizontal: 10,
                        paddingVertical: 5,
                        borderRadius: radius.full,
                        backgroundColor: selected ? colors.accentSoft : colors.surface,
                        borderWidth: 1,
                        borderColor: selected ? colors.accentBorder : colors.border,
                        opacity: pressed ? 0.75 : 1,
                      })}
                    >
                      <Text
                        numberOfLines={1}
                        style={[
                          typography.caption,
                          {
                            color: selected ? colors.accent : colors.textSecondary,
                            fontWeight: selected ? '700' : '500',
                            maxWidth: 180,
                          },
                        ]}
                      >
                        {m.title}
                      </Text>
                    </Pressable>
                  );
                })}
              {currentMilestoneId ? (
                <Pressable
                  disabled={busyItemId === item.id}
                  onPress={() => void handleAssignMilestone(item, null)}
                  style={({ pressed }) => ({
                    paddingHorizontal: 10,
                    paddingVertical: 5,
                    borderRadius: radius.full,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                    Unschedule
                  </Text>
                </Pressable>
              ) : null}
            </View>
          </View>
        ) : null}
      </View>
    );
  };

  const summaryReadout = (
    <Text
      numberOfLines={1}
      style={[typography.caption, typography.tabular, { color: colors.textMuted, flexShrink: 1 }]}
    >
      {`${visibleMilestones.length} milestone${visibleMilestones.length === 1 ? '' : 's'}`}
      {summary.total > 0 ? ` · ${summary.done}/${summary.total} shipped` : ''}
      {summary.blocked > 0 ? (
        <Text style={{ color: colors.danger, fontWeight: '600' }}>
          {` · ${summary.blocked} blocked`}
        </Text>
      ) : null}
      {projectStalledItems.length > 0 ? (
        <Text style={{ color: colors.warning, fontWeight: '600' }}>
          {` · ${formatStalledBadgeLabel(projectStalledItems.length)}`}
        </Text>
      ) : null}
    </Text>
  );

  const handleRefresh = async () => {
    await Promise.all([refreshAll(), onRefreshStalled?.()]);
  };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Merged Search + Filter Header directly below the Work tab switcher */}
      <ListFilterHeader
        query={query}
        onChangeQuery={setQuery}
        placeholder="Search milestones, tasks…"
        clearLabel="Clear milestone search"
        filterSections={milestoneFilterSections}
        summary={summaryReadout}
        rightAction={
          canWrite ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="New Milestone"
              onPress={onNewMilestone}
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
                New Milestone
              </Text>
            </Pressable>
          ) : null
        }
      />

      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={loading}
        onRefresh={handleRefresh}
        contentContainerStyle={{
          padding: spacing.lg,
          paddingBottom: spacing.xxl + 32,
          gap: spacing.md,
          maxWidth: 960,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        <StalledItemsPanel
          items={visibleStalledItems}
          agents={agents}
          onPressItem={(stalled) => router.push(`/item/${encodeURIComponent(stalled.item_id)}`)}
        />

        {/* Empty roadmap state */}
        {visibleMilestones.length === 0 ? (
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
            <Icon
              name={hasActiveFilter ? 'search' : 'sparkles'}
              size={28}
              color={hasActiveFilter ? colors.textMuted : colors.accent}
            />
            <Text style={[typography.headline, { color: colors.text }]}>
              {hasActiveFilter ? 'No matching milestones' : 'No milestones yet'}
            </Text>
            <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center', maxWidth: 420 }]}>
              {trimmedQuery
                ? `No milestones or scheduled tasks match "${query.trim()}".`
                : hasActiveFilter
                  ? 'Reset the status filter above to see every milestone.'
                  : 'Group work items into milestones to track release progress, target dates, and open blockers in one view.'}
            </Text>
            {hasActiveFilter ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  setQuery('');
                  setStatusFilters(['open']);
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
            ) : canWrite ? (
              <Pressable
                accessibilityRole="button"
                onPress={onNewMilestone}
                style={({ pressed }) => ({
                  marginTop: spacing.xs,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.lg,
                  paddingVertical: 10,
                  borderRadius: radius.full,
                  backgroundColor: colors.accent,
                  opacity: pressed ? 0.82 : 1,
                })}
              >
                <Icon name="plus" size={15} color={colors.onAccent} />
                <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                  Create First Milestone
                </Text>
              </Pressable>
            ) : null}
          </View>
        ) : (
        /* Milestone timeline cards */
        <View style={{ gap: spacing.md }}>
          {visibleMilestones.map((m, idx) => {
            const scheduled = itemsByMilestone.get(m.id) ?? [];
            const milestoneStalledCount = stalledGroups.countByMilestoneId[m.id] ?? 0;
            const collapsed = isCollapsed(m);
            const pct =
              m.counts.total > 0 ? Math.round((m.counts.done / m.counts.total) * 100) : 0;
            const dateInfo = formatTargetDate(m.target_date);
            const isOverdue =
              Boolean(dateInfo?.overdue) && m.status !== 'completed' && m.status !== 'archived';
            const dotColor =
              m.status === 'completed'
                ? colors.success
                : m.status === 'active'
                  ? colors.accent
                  : colors.textMuted;
            const isLast = idx === visibleMilestones.length - 1;

            return (
              <View
                key={m.id}
                style={{
                  flexDirection: 'row',
                  alignItems: 'stretch',
                  gap: spacing.sm,
                }}
              >
                {/* Left timeline rail */}
                <View style={{ width: 16, alignItems: 'center', paddingTop: 18 }}>
                  <View
                    style={{
                      width: 11,
                      height: 11,
                      borderRadius: 6,
                      backgroundColor: dotColor,
                      borderWidth: 2,
                      borderColor: colors.canvas,
                    }}
                  />
                  {!isLast ? (
                    <View
                      style={{
                        flex: 1,
                        width: 2,
                        marginTop: 4,
                        backgroundColor: colors.borderSubtle,
                      }}
                    />
                  ) : null}
                </View>

                {/* Milestone card */}
                <View
                  style={{
                    flex: 1,
                    backgroundColor: colors.surface,
                    borderRadius: radius.lg,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor:
                      m.status === 'active' ? colors.accentBorder : colors.border,
                    padding: spacing.md,
                    gap: spacing.sm,
                    opacity: m.status === 'archived' ? 0.72 : 1,
                  }}
                >
                  {/* Card header */}
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'flex-start',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => toggleCollapsed(m)}
                      style={{ flex: 1, minWidth: 0, gap: 6 }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 6,
                          flexWrap: 'wrap',
                        }}
                      >
                        <Icon
                          name={collapsed ? 'chevron-right' : 'chevron-down'}
                          size={15}
                          color={colors.textMuted}
                        />
                        <Text
                          style={[
                            typography.headline,
                            { color: colors.text, flexShrink: 1 },
                          ]}
                        >
                          {m.title}
                        </Text>
                        <Badge
                          label={milestoneStatusLabel(m.status)}
                          tone={milestoneStatusTone(m.status)}
                        />
                        {m.auto_drive ? (
                          <Badge label="Auto-drive" tone="accent" icon="now" />
                        ) : null}
                        {milestoneStalledCount > 0 ? (
                          <Badge
                            label={formatStalledBadgeLabel(milestoneStalledCount)}
                            tone="warning"
                            icon="alert"
                          />
                        ) : null}
                        {dateInfo ? (
                          <Badge
                            label={dateInfo.label}
                            tone={isOverdue ? 'danger' : 'neutral'}
                            icon="clock"
                          />
                        ) : null}
                      </View>
                      {m.description.trim() ? (
                        <Text
                          numberOfLines={collapsed ? 1 : 4}
                          style={[typography.caption, { color: colors.textSecondary, paddingLeft: 21 }]}
                        >
                          {m.description.trim()}
                        </Text>
                      ) : null}
                    </Pressable>

                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                      {m.thread_id ? (
                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel={`Open tracking thread for ${m.title}`}
                          onPress={() => router.push(`/thread/${m.thread_id}`)}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 4,
                            paddingHorizontal: 10,
                            paddingVertical: 5,
                            borderRadius: radius.full,
                            backgroundColor: colors.surfaceRaised,
                            borderWidth: 1,
                            borderColor: colors.border,
                            opacity: pressed ? 0.75 : 1,
                          })}
                        >
                          <Icon name="chat" size={12} color={colors.textSecondary} />
                          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                            Thread
                          </Text>
                        </Pressable>
                      ) : null}
                      {canWrite ? (
                        <>
                          {m.status !== 'archived' ? (
                            <Pressable
                              accessibilityRole="button"
                              accessibilityLabel={`Add new task to ${m.title}`}
                              onPress={() => onAddTaskToMilestone(m.id)}
                              style={({ pressed }) => ({
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 4,
                                paddingHorizontal: 10,
                                paddingVertical: 5,
                                borderRadius: radius.full,
                                backgroundColor: colors.accentSoft,
                                borderWidth: 1,
                                borderColor: colors.accentBorder,
                                opacity: pressed ? 0.75 : 1,
                              })}
                            >
                              <Icon name="plus" size={12} color={colors.accent} />
                              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                                Task
                              </Text>
                            </Pressable>
                          ) : null}
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={`Edit ${m.title}`}
                            onPress={() => onEditMilestone(m)}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: 4,
                              paddingHorizontal: 10,
                              paddingVertical: 5,
                              borderRadius: radius.sm,
                              backgroundColor: colors.surfaceRaised,
                              borderWidth: 1,
                              borderColor: colors.border,
                              opacity: pressed ? 0.75 : 1,
                            })}
                          >
                            <Icon name="edit" size={12} color={colors.textSecondary} />
                            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                              Edit
                            </Text>
                          </Pressable>
                        </>
                      ) : null}
                    </View>
                  </View>

                  {/* Server-computed progress bar & breakdown */}
                  <View style={{ gap: 6 }}>
                    <View
                      style={{
                        height: 7,
                        borderRadius: 4,
                        backgroundColor: colors.surfaceMuted,
                        overflow: 'hidden',
                      }}
                    >
                      <View
                        style={{
                          height: '100%',
                          width: `${pct}%`,
                          borderRadius: 4,
                          backgroundColor:
                            pct === 100 && m.counts.total > 0 ? colors.success : colors.accent,
                        }}
                      />
                    </View>
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: 8,
                      }}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.text, fontWeight: '700' },
                          ]}
                        >
                          {`${m.counts.done}/${m.counts.total} done (${pct}%)`}
                        </Text>
                        {m.counts.in_progress > 0 ? (
                          <Text style={[typography.caption, typography.tabular, { color: colors.warning }]}>
                            {`${m.counts.in_progress} in progress`}
                          </Text>
                        ) : null}
                        {m.counts.in_review > 0 ? (
                          <Text style={[typography.caption, typography.tabular, { color: colors.accent }]}>
                            {`${m.counts.in_review} in review`}
                          </Text>
                        ) : null}
                        {m.counts.blocked > 0 ? (
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.danger, fontWeight: '700' },
                            ]}
                          >
                            {`${m.counts.blocked} blocked`}
                          </Text>
                        ) : null}
                      </View>
                    </View>
                  </View>

                  {/* Scheduled items list */}
                  {!collapsed ? (
                    scheduled.length === 0 ? (
                      <View
                        style={{
                          paddingVertical: spacing.sm,
                          paddingHorizontal: spacing.md,
                          borderRadius: radius.md,
                          backgroundColor: colors.surfaceMuted,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          No items scheduled yet — add a task or schedule one from Unscheduled below.
                        </Text>
                      </View>
                    ) : (
                      <View style={{ gap: 6, marginTop: 2 }}>
                        {scheduled.map((item) => renderItemRow(item, m.id))}
                      </View>
                    )
                  ) : null}
                </View>
              </View>
            );
          })}
        </View>
      )}

      {/* Unscheduled bucket */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.lg,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.border,
          padding: spacing.md,
          gap: spacing.sm,
        }}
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8 }}>
            <Text style={[typography.sectionTitle, { color: colors.textSecondary }]}>
              Unscheduled
            </Text>
            <Badge label={String(unscheduledItems.length)} tone="muted" mono />
          </View>
          {totalUnscheduledDone > 0 ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => setShowDoneUnscheduled((v) => !v)}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                {showDoneUnscheduled
                  ? 'Hide completed'
                  : `Show ${totalUnscheduledDone} completed`}
              </Text>
            </Pressable>
          ) : null}
        </View>

        {unscheduledItems.length === 0 ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            All active items are scheduled into milestones.
          </Text>
        ) : (
          <View style={{ gap: 6 }}>
            {unscheduledItems.map((item) => renderItemRow(item, null))}
          </View>
        )}
      </View>
      </BridgeRefreshScrollView>
    </View>
  );
}
