import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React, { useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  Text,
  View,
} from 'react-native';

import { ActiveRunPill } from '@/components/active-run-pill';
import { Badge, type BadgeTone } from '@/components/badge';
import {
  BridgeFilterActiveTags,
  BridgeFilterDropdown,
  type BridgeFilterSection,
} from '@/components/bridge-filter-dropdown';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { ReviewMarksRow } from '@/components/review-marks-row';
import { VerificationBadge } from '@/components/verification-panel';
import {
  BUCKET_ORDER,
  buildItemStatusMap,
  classifyModel,
  countOpenDependencyBlockers,
  PRIORITY_ORDER,
  sanitizeHttpUrl,
  shortSha,
} from '@/lib/format';
import { isRunActiveState } from '@/lib/run-lifecycle';
import { matchRunsForItem } from '@/lib/run-summary';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ReviewBucket, ReviewSummary, WorkItem } from '@/types/bridge';

function bucketColor(bucket: ReviewBucket, colors: ReturnType<typeof useAppTheme>['colors']): string {
  switch (bucket) {
    case 'needs_zane':
    case 'needs_author':
      return colors.danger;
    case 'needs_reviewer':
      return colors.warning;
    case 'running':
      return colors.accent;
    case 'ready':
      return colors.success;
  }
}

function bucketTone(bucket: ReviewBucket): BadgeTone {
  switch (bucket) {
    case 'needs_zane':
    case 'needs_author':
      return 'danger';
    case 'needs_reviewer':
      return 'warning';
    case 'running':
      return 'accent';
    case 'ready':
      return 'success';
  }
}

function bucketIcon(bucket: ReviewBucket): IconName {
  switch (bucket) {
    case 'needs_zane':
      return 'alert';
    case 'needs_reviewer':
      return 'clock';
    case 'needs_author':
      return 'x-circle';
    case 'running':
      return 'refresh';
    case 'ready':
      return 'check-circle';
  }
}

function fallbackSummary(
  item: WorkItem,
  statusById: ReadonlyMap<string, WorkItem['status']>,
): ReviewSummary {
  const isDraft = item.kind === 'pr' && item.status === 'in_progress';
  const hasOpenDep =
    item.status === 'blocked' && countOpenDependencyBlockers(item, statusById) > 0;
  const status =
    item.status === 'blocked'
      ? hasOpenDep
        ? 'Waiting on dependencies'
        : 'Needs Zane'
      : item.status === 'changes_requested'
        ? 'Changes requested'
        : isDraft
          ? 'Draft PR'
          : 'Waiting for reviewer';
  const bucket: ReviewBucket =
    item.status === 'blocked'
      ? hasOpenDep
        ? 'running'
        : 'needs_zane'
      : item.status === 'changes_requested'
        ? 'needs_author'
        : isDraft
          ? 'running'
          : 'needs_reviewer';
  return {
    review_status: status,
    review_bucket: bucket,
    review_marks: {
      neon: { state: 'waiting', label: 'Waiting', stale: false },
      tuppence: { state: 'waiting', label: 'Waiting', stale: false },
      checks: { state: 'none', label: 'No checks', stale: false },
    },
    head_sha: item.head_sha ?? null,
    is_draft: isDraft,
    merge_gate_passed: false,
    gate_blockers: ['Waiting for server review gate summary'],
    next_actor: null,
    last_reviewed_sha: null,
  };
}

function isDraftReviewItem(item: WorkItem, summary: ReviewSummary): boolean {
  return Boolean(
    item.is_draft ||
      summary.is_draft ||
      (item.kind === 'pr' && item.status === 'in_progress'),
  );
}

/**
 * Reviews only surfaces items that are actively in review — never unstarted backlog/ready
 * or non-PR in-progress tasks (which belong on the Work tab). Draft/WIP PRs are hidden from
 * the default "Ready" view and shown only when the user opts into "+ Drafts".
 */
function isItemInReviewView(
  item: WorkItem,
  summary: ReviewSummary,
  includeDrafts: boolean,
): boolean {
  if (
    item.status === 'merged' ||
    item.status === 'closed' ||
    item.status === 'backlog' ||
    item.status === 'ready'
  ) {
    return false;
  }
  const draft = isDraftReviewItem(item, summary);
  if (draft) {
    return includeDrafts;
  }
  if (
    item.status === 'in_review' ||
    item.status === 'changes_requested' ||
    item.status === 'approved'
  ) {
    return true;
  }
  return item.status === 'blocked' && (item.kind === 'pr' || item.pr_number != null);
}

function isSyncStale(iso?: string | null): boolean {
  if (!iso) return true;
  const parsed = Date.parse(iso);
  if (Number.isNaN(parsed)) return true;
  return Date.now() - parsed > 10 * 60 * 1000;
}

export function ReviewsScreen() {
  const { colors } = useAppTheme();
  const router = useRouter();
  const {
    items,
    agents,
    activeRuns,
    openRunInspector,
    reviewSummaries,
    activeProject,
    activeProjectSlug,
    bridges,
    loading,
    syncingGitHub,
    refreshAll,
    syncGitHub,
    loadVerifications,
    copyText,
  } = useBridgeStore();

  const [query, setQuery] = useState('');
  const [scope, setScope] = useState<'ready' | 'drafts'>('ready');
  const [bucketFilters, setBucketFilters] = useState<string[]>(['all']);

  useEffect(() => {
    if (!activeProjectSlug) return;
    void loadVerifications({ project_slug: activeProjectSlug, limit: 100 });
  }, [activeProjectSlug, loadVerifications]);

  const itemStatusById = useMemo(() => buildItemStatusMap(items), [items]);

  const draftPrCount = useMemo(() => {
    let count = 0;
    for (const item of items) {
      if (activeProjectSlug && item.project_slug !== activeProjectSlug) continue;
      if (item.status === 'merged' || item.status === 'closed') continue;
      const summary = reviewSummaries[item.id] ?? fallbackSummary(item, itemStatusById);
      if (isDraftReviewItem(item, summary)) {
        count += 1;
      }
    }
    return count;
  }, [items, reviewSummaries, activeProjectSlug, itemStatusById]);

  const scopedEntries = useMemo(() => {
    const includeDrafts = scope === 'drafts';
    return items
      .filter((item) => {
        if (activeProjectSlug && item.project_slug !== activeProjectSlug) return false;
        const summary = reviewSummaries[item.id] ?? fallbackSummary(item, itemStatusById);
        return isItemInReviewView(item, summary, includeDrafts);
      })
      .map((item) => ({
        item,
        summary: reviewSummaries[item.id] ?? fallbackSummary(item, itemStatusById),
      }))
      .sort((a, b) => {
        const ba = BUCKET_ORDER[a.summary.review_bucket] ?? 9;
        const bb = BUCKET_ORDER[b.summary.review_bucket] ?? 9;
        if (ba !== bb) return ba - bb;
        const pa = PRIORITY_ORDER[a.item.priority] ?? 9;
        const pb = PRIORITY_ORDER[b.item.priority] ?? 9;
        if (pa !== pb) return pa - pb;
        return b.item.updated_at.localeCompare(a.item.updated_at);
      });
  }, [items, reviewSummaries, activeProjectSlug, scope, itemStatusById]);

  const queryMatchedEntries = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return scopedEntries;
    return scopedEntries.filter(({ item, summary }) => {
      const authorLabel = classifyModel(item.author_model, item.author_id).label;
      const hay = [
        item.pr_number ? `#${item.pr_number} ${item.pr_number}` : '',
        item.title,
        item.branch ?? '',
        summary.head_sha ?? item.head_sha ?? '',
        item.author_id ?? '',
        authorLabel,
      ]
        .join(' ')
        .toLowerCase();
      return hay.includes(q);
    });
  }, [query, scopedEntries]);

  const bucketCounts = useMemo(() => {
    const counts: Record<ReviewBucket, number> = {
      needs_zane: 0,
      needs_reviewer: 0,
      needs_author: 0,
      running: 0,
      ready: 0,
    };
    for (const entry of queryMatchedEntries) {
      counts[entry.summary.review_bucket] += 1;
    }
    return counts;
  }, [queryMatchedEntries]);

  const entries = useMemo(() => {
    if (bucketFilters.includes('all') || bucketFilters.length === 0) return queryMatchedEntries;
    return queryMatchedEntries.filter((e) => bucketFilters.includes(e.summary.review_bucket));
  }, [bucketFilters, queryMatchedEntries]);

  const githubSyncStale = bridges.github.enabled && isSyncStale(bridges.github.last_sync_at);

  const isDefaultBucket = bucketFilters.length === 1 && bucketFilters[0] === 'all';
  const hasActiveSearchOrFilter = Boolean(query.trim()) || scope !== 'ready' || !isDefaultBucket;

  const reviewFilterSections = useMemo<BridgeFilterSection[]>(
    () => [
      {
        id: 'scope',
        label: 'Scope',
        multi: false,
        selected: [scope],
        defaultValue: ['ready'],
        onChange: (next) => {
          const nextScope = (next[0] as 'ready' | 'drafts') ?? 'ready';
          setScope(nextScope);
          if (nextScope === 'ready') {
            setBucketFilters((prev) => {
              const cleaned = prev.filter((id) => id !== 'running');
              return cleaned.length === 0 ? ['all'] : cleaned;
            });
          }
        },
        options: [
          {
            id: 'ready',
            label: 'Ready for Review',
            icon: 'reviews',
            tone: 'accent',
          },
          {
            id: 'drafts',
            label: 'Include Drafts',
            count: draftPrCount,
            icon: 'edit',
            tone: 'neutral',
          },
        ],
      },
      {
        id: 'state',
        label: 'State',
        multi: true,
        selected: bucketFilters,
        defaultValue: ['all'],
        catchAllIds: ['all'],
        onChange: setBucketFilters,
        options: [
          { id: 'all', label: 'All Open', count: queryMatchedEntries.length, icon: 'layers', tone: 'neutral' },
          { id: 'ready', label: 'Ready to Merge', count: bucketCounts.ready, icon: 'check-circle', tone: 'success' },
          { id: 'needs_reviewer', label: 'Needs Review', count: bucketCounts.needs_reviewer, icon: 'clock', tone: 'warning' },
          { id: 'needs_author', label: 'Changes / Fail', count: bucketCounts.needs_author, icon: 'x-circle', tone: 'danger' },
          ...(scope === 'drafts' || bucketCounts.running > 0
            ? [
                {
                  id: 'running',
                  label: scope === 'drafts' ? 'Draft / Checks' : 'Checks',
                  count: bucketCounts.running,
                  icon: 'refresh' as const,
                  tone: 'accent' as const,
                },
              ]
            : []),
          ...(bucketCounts.needs_zane > 0
            ? [
                {
                  id: 'needs_zane',
                  label: 'Needs Zane',
                  count: bucketCounts.needs_zane,
                  icon: 'alert' as const,
                  tone: 'danger' as const,
                },
              ]
            : []),
        ],
      },
    ],
    [bucketCounts, bucketFilters, draftPrCount, queryMatchedEntries.length, scope],
  );

  const countLabel = `${entries.length} ${entries.length === 1 ? 'PR' : 'PRs'}`;

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Pinned Flush Two-Row Header: Row 1 Search + Sync Icon, Row 2 Filter Dropdown + Quiet Status */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          paddingTop: spacing.sm,
          paddingBottom: spacing.sm + 2,
        }}
      >
        <View
          style={{
            maxWidth: 980,
            width: '100%',
            alignSelf: 'center',
            paddingHorizontal: spacing.lg,
            gap: spacing.sm,
          }}
        >
          {/* Row 1: Search bar + compact Sync icon */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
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
                placeholder="Search PRs, #num, author, SHA…"
                placeholderTextColor={colors.textMuted}
                autoCorrect={false}
                autoCapitalize="none"
                returnKeyType="search"
                style={{
                  flex: 1,
                  alignSelf: 'stretch',
                  color: colors.text,
                  fontSize: 14,
                  paddingVertical: 6,
                  minWidth: 0,
                }}
              />
              {query.length > 0 ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Clear PR search"
                  onPress={() => setQuery('')}
                  hitSlop={8}
                  style={({ pressed }) => ({
                    width: 24,
                    height: 24,
                    borderRadius: radius.full,
                    alignItems: 'center',
                    justifyContent: 'center',
                    backgroundColor: colors.neutralSoft,
                    opacity: pressed ? 0.7 : 1,
                  })}
                >
                  <Icon name="close" size={12} color={colors.textSecondary} />
                </Pressable>
              ) : null}
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Sync GitHub PRs"
              disabled={syncingGitHub}
              onPress={() => void syncGitHub()}
              style={({ pressed }) => ({
                width: 38,
                height: 38,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                alignItems: 'center',
                justifyContent: 'center',
                flexShrink: 0,
                backgroundColor: bridges.github.error
                  ? colors.dangerSoft
                  : githubSyncStale
                    ? colors.warningSoft
                    : colors.surfaceRaised,
                borderWidth: 1,
                borderColor: bridges.github.error
                  ? colors.dangerBorder
                  : githubSyncStale
                    ? colors.warningBorder
                    : colors.border,
                opacity: syncingGitHub ? 0.7 : pressed ? 0.75 : 1,
              })}
            >
              {syncingGitHub ? (
                <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Syncing GitHub" />
              ) : (
                <Icon
                  name="refresh"
                  size={16}
                  color={
                    bridges.github.error
                      ? colors.danger
                      : githubSyncStale
                        ? colors.warning
                        : colors.accent
                  }
                />
              )}
            </Pressable>
          </View>

          {/* Row 2: Unified Filter Dropdown + Quiet Count & Sync Freshness */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <BridgeFilterDropdown sections={reviewFilterSections} align="left" compact />

            <Text
              numberOfLines={1}
              style={[
                typography.caption,
                typography.tabular,
                {
                  color: bridges.github.error
                    ? colors.danger
                    : githubSyncStale
                      ? colors.warning
                      : colors.textMuted,
                  fontWeight: bridges.github.error || githubSyncStale ? '600' : '500',
                  flexShrink: 1,
                },
              ]}
            >
              {syncingGitHub ? (
                `${countLabel} · Syncing…`
              ) : bridges.github.error ? (
                `${countLabel} · Sync error`
              ) : bridges.github.last_sync_at ? (
                <>
                  {`${countLabel} · ${githubSyncStale ? 'Stale · ' : 'Synced '}`}
                  <RelativeTime iso={bridges.github.last_sync_at} />
                </>
              ) : (
                `${countLabel}${bridges.github.enabled ? ' · Not synced' : ''}`
              )}
            </Text>
          </View>

          <BridgeFilterActiveTags sections={reviewFilterSections} />
        </View>
      </View>

      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={loading}
        onRefresh={() => refreshAll()}
        style={{ flex: 1, backgroundColor: colors.canvas }}
        contentContainerStyle={{
          padding: spacing.lg,
          paddingBottom: spacing.xxl + 24,
          gap: spacing.md,
          maxWidth: 980,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        {/* Conditional GitHub Sync Error Banner — only shown when sync fails */}
        {bridges.github.error ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 180 }}>
              <Icon name="alert" size={14} color={colors.danger} />
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '600', flex: 1 }]}>
                {`GitHub sync failed: ${bridges.github.error}`}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Retry GitHub sync"
              disabled={syncingGitHub}
              onPress={() => void syncGitHub()}
              style={({ pressed }) => ({
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 5,
                borderRadius: radius.sm,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                opacity: syncingGitHub ? 0.55 : pressed ? 0.78 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                Retry
              </Text>
            </Pressable>
          </View>
        ) : null}

        {/* Head-Bound Review Gate List */}
        {entries.length === 0 ? (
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
              name={hasActiveSearchOrFilter ? 'search' : 'check-circle'}
              size={30}
              color={hasActiveSearchOrFilter ? colors.textMuted : colors.success}
            />
            <Text style={[typography.headline, { color: colors.text }]}>
              {hasActiveSearchOrFilter ? 'No matching PRs' : 'Review queue is clear'}
            </Text>
            <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
              {query.trim()
                ? `No pull requests match "${query.trim()}".`
                : isDefaultBucket
                  ? scope === 'ready' && draftPrCount > 0
                    ? `No non-draft reviews waiting. ${draftPrCount} draft ${draftPrCount === 1 ? 'PR is' : 'PRs are'} hidden under Include Drafts.`
                    : 'All ready pull requests are reviewed and up to date.'
                  : 'Reset the filter above to view every item in the review queue.'}
            </Text>
            {hasActiveSearchOrFilter ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  setQuery('');
                  setScope('ready');
                  setBucketFilters(['all']);
                }}
                style={({ pressed }) => ({
                  marginTop: spacing.xs,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 7,
                  borderRadius: radius.full,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Clear search &amp; filters
                </Text>
              </Pressable>
            ) : null}
          </View>
        ) : (
        <View
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          {entries.map(({ item, summary }, idx) => {
            const outcomeColor = bucketColor(summary.review_bucket, colors);
            const sha8 = shortSha(summary.head_sha ?? item.head_sha, 8);
            const reviewedSha8 = shortSha(summary.last_reviewed_sha, 8);
            const hasHeadDrift = Boolean(sha8 && reviewedSha8 && sha8.toLowerCase() !== reviewedSha8.toLowerCase());
            const prUrl = sanitizeHttpUrl(item.pr_url);
            const authorInfo = classifyModel(item.author_model, item.author_id);
            const blockers = summary.gate_blockers ?? [];
            const itemLiveRuns = matchRunsForItem(item, activeRuns).filter((r) =>
              isRunActiveState(r.state),
            );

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
                  gap: spacing.sm,
                })}
              >
                {/* Line 1: #PR + Title + Draft badge + Right-edge SHA copy & GitHub link */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <View style={{ flex: 1, minWidth: 180, gap: 4 }}>
                    <Text
                      numberOfLines={2}
                      style={[typography.headline, { color: colors.text }]}
                    >
                      {item.pr_number ? (
                        <Text style={[typography.mono, { color: colors.accent, fontWeight: '700' }]}>
                          {`#${item.pr_number} `}
                        </Text>
                      ) : item.external_id ? (
                        <Text style={[typography.mono, { color: colors.accent, fontWeight: '700' }]}>
                          {`${item.external_id} `}
                        </Text>
                      ) : null}
                      {item.title}
                    </Text>
                  </View>

                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                    {summary.is_draft ? <Badge label="DRAFT" tone="muted" /> : null}
                    {sha8 ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Copy head SHA ${sha8}`}
                        onPress={(e) => {
                          e.stopPropagation();
                          void copyText(item.head_sha!, `Copied ${sha8}`);
                        }}
                        style={({ pressed: shaPressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          minHeight: 30,
                          paddingHorizontal: spacing.sm,
                          borderRadius: radius.sm,
                          backgroundColor: colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: colors.border,
                          opacity: shaPressed ? 0.7 : 1,
                        })}
                      >
                        <Text style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                          {sha8}
                        </Text>
                        <Icon name="copy" size={11} color={colors.textMuted} />
                      </Pressable>
                    ) : null}
                    {prUrl ? (
                      <Pressable
                        accessibilityRole="link"
                        accessibilityLabel={`Open PR #${item.pr_number} on GitHub`}
                        onPress={(e) => {
                          e.stopPropagation();
                          void Linking.openURL(prUrl);
                        }}
                        style={({ pressed: linkPressed }) => ({
                          width: 30,
                          height: 30,
                          borderRadius: radius.sm,
                          backgroundColor: colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: colors.border,
                          alignItems: 'center',
                          justifyContent: 'center',
                          opacity: linkPressed ? 0.7 : 1,
                        })}
                      >
                        <Icon name="external-link" size={13} color={colors.textSecondary} />
                      </Pressable>
                    ) : null}
                  </View>
                </View>

                {/* Line 2: Exact head outcome + Next actor + Head-drift badge */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 1 }}>
                    <Icon name={bucketIcon(summary.review_bucket)} size={15} color={outcomeColor} />
                    <Text
                      style={[
                        typography.subhead,
                        { color: outcomeColor, fontWeight: '600', flexShrink: 1 },
                      ]}
                    >
                      {summary.review_status}
                    </Text>
                  </View>

                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                    {itemLiveRuns.map((run) => {
                      const runAgent = agents.find(
                        (a) => a.agent_id.toLowerCase() === run.agent_id.toLowerCase(),
                      );
                      return (
                        <ActiveRunPill
                          key={run.id}
                          run={run}
                          agentLabel={runAgent?.display_name || run.agent_id}
                          onPress={openRunInspector}
                        />
                      );
                    })}
                    <VerificationBadge
                      projectSlug={item.project_slug}
                      sha={summary.head_sha ?? item.head_sha}
                    />
                    {hasHeadDrift ? (
                      <Badge
                        label={`Reviewed ${reviewedSha8} → ${sha8}`}
                        tone="warning"
                        icon="alert"
                        mono
                      />
                    ) : null}
                    {summary.next_actor ? (
                      <Badge
                        label={
                          summary.merge_gate_passed
                            ? 'Gate passed'
                            : `Next: ${summary.next_actor}`
                        }
                        tone={bucketTone(summary.review_bucket)}
                      />
                    ) : null}
                  </View>
                </View>

                {/* Line 3: Fixed-order Neon · Tuppence · Checks marks */}
                <ReviewMarksRow marks={summary.review_marks} />

                {/* Line 4: Exact merge-gate status / blockers bound to head_sha */}
                {summary.merge_gate_passed && sha8 ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 5,
                      borderRadius: radius.sm,
                      backgroundColor: colors.successSoft,
                      borderWidth: 1,
                      borderColor: colors.successBorder,
                      alignSelf: 'flex-start',
                      maxWidth: '100%',
                    }}
                  >
                    <Icon name="check-circle" size={13} color={colors.success} />
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.success, fontWeight: '600', flexShrink: 1 },
                      ]}
                    >
                      {`Merge gate green on ${sha8} (cross-model approved + checks passing)`}
                    </Text>
                  </View>
                ) : blockers.length > 0 ? (
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    {blockers.map((reason) => (
                      <View
                        key={reason}
                        style={{
                          maxWidth: '100%',
                          flexShrink: 1,
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 4,
                          borderRadius: radius.sm,
                          backgroundColor: colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.textSecondary, flexShrink: 1 },
                          ]}
                        >
                          {reason}
                        </Text>
                      </View>
                    ))}
                  </View>
                ) : null}

                {/* Line 5: Compact branch + author + freshness footer */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flexShrink: 1 }}>
                    {item.branch ? (
                      <Text
                        numberOfLines={1}
                        style={[typography.mono, { color: colors.textMuted, fontSize: 11.5, maxWidth: 260 }]}
                      >
                        {item.branch}
                      </Text>
                    ) : null}
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {authorInfo.label}
                    </Text>
                  </View>
                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                    <RelativeTime iso={item.updated_at} />
                  </Text>
                </View>
              </Pressable>
            );
          })}
        </View>
      )}
      </BridgeRefreshScrollView>
    </View>
  );
}
