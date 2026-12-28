import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React, { useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { ActiveRunPill } from '@/components/active-run-pill';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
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

type BucketFilter = 'all' | ReviewBucket;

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

  const [scope, setScope] = useState<'ready' | 'drafts'>('ready');
  const [bucketFilter, setBucketFilter] = useState<BucketFilter>('all');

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

  const bucketCounts = useMemo(() => {
    const counts: Record<ReviewBucket, number> = {
      needs_zane: 0,
      needs_reviewer: 0,
      needs_author: 0,
      running: 0,
      ready: 0,
    };
    for (const entry of scopedEntries) {
      counts[entry.summary.review_bucket] += 1;
    }
    return counts;
  }, [scopedEntries]);

  const entries = useMemo(() => {
    if (bucketFilter === 'all') return scopedEntries;
    return scopedEntries.filter((e) => e.summary.review_bucket === bucketFilter);
  }, [bucketFilter, scopedEntries]);

  const githubSyncStale = bridges.github.enabled && isSyncStale(bridges.github.last_sync_at);
  const repoLabel = bridges.github.repo || activeProject?.repo || null;

  const filterChips: { id: BucketFilter; label: string; count: number; tone?: BadgeTone }[] = [
    { id: 'all', label: 'All', count: scopedEntries.length },
    { id: 'ready', label: 'Ready', count: bucketCounts.ready, tone: 'success' },
    { id: 'needs_reviewer', label: 'Needs review', count: bucketCounts.needs_reviewer, tone: 'warning' },
    { id: 'needs_author', label: 'Changes / Fail', count: bucketCounts.needs_author, tone: 'danger' },
    ...(scope === 'drafts' || bucketCounts.running > 0
      ? [
          {
            id: 'running' as const,
            label: scope === 'drafts' ? 'Draft / Checks' : 'Checks',
            count: bucketCounts.running,
            tone: 'accent' as const,
          },
        ]
      : []),
    ...(bucketCounts.needs_zane > 0
      ? [{ id: 'needs_zane' as const, label: 'Needs Zane', count: bucketCounts.needs_zane, tone: 'danger' as const }]
      : []),
  ];

  return (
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
      {/* Mission Control Header: Read-only GitHub source-of-truth & sync freshness */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.lg,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: bridges.github.error
            ? colors.dangerBorder
            : githubSyncStale
              ? colors.warningBorder
              : colors.border,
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
            gap: spacing.sm,
          }}
        >
          <View style={{ flex: 1, minWidth: 180, gap: 4 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Icon name="shield" size={16} color={colors.accent} />
              <Text style={[typography.headline, { color: colors.text }]}>
                Mission Control
              </Text>
              <Badge label="Read-only · Head-bound" tone="neutral" icon="lock" />
            </View>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              {repoLabel ? (
                <Text style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                  {repoLabel}
                </Text>
              ) : null}
              {bridges.github.error ? (
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                  {`· Sync error: ${bridges.github.error}`}
                </Text>
              ) : bridges.github.last_sync_at ? (
                <Text
                  style={[
                    typography.caption,
                    { color: githubSyncStale ? colors.warning : colors.textMuted },
                  ]}
                >
                  {repoLabel ? '· Synced ' : 'Synced '}
                  <RelativeTime iso={bridges.github.last_sync_at} />
                </Text>
              ) : (
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {repoLabel ? '· Not synced yet' : 'GitHub repo not configured'}
                </Text>
              )}
            </View>
          </View>

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <View
              style={{
                flexDirection: 'row',
                backgroundColor: colors.canvas,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                padding: 3,
                gap: 3,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              {(['ready', 'drafts'] as const).map((mode) => {
                const active = scope === mode;
                const label =
                  mode === 'ready'
                    ? 'Ready'
                    : draftPrCount > 0
                      ? `+ Drafts (${draftPrCount})`
                      : '+ Drafts';
                return (
                  <Pressable
                    key={mode}
                    accessibilityRole="tab"
                    accessibilityState={{ selected: active }}
                    onPress={() => {
                      setScope(mode);
                      if (mode === 'ready' && bucketFilter === 'running') {
                        setBucketFilter('all');
                      }
                    }}
                    style={{
                      minHeight: 32,
                      paddingHorizontal: spacing.sm,
                      borderRadius: radius.sm,
                      backgroundColor: active ? colors.accentSoft : 'transparent',
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : 'transparent',
                      justifyContent: 'center',
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '500',
                        },
                      ]}
                    >
                      {label}
                    </Text>
                  </Pressable>
                );
              })}
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Sync GitHub PRs"
              disabled={syncingGitHub}
              onPress={() => void syncGitHub()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 38,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: syncingGitHub ? 0.55 : pressed ? 0.78 : 1,
              })}
            >
              {syncingGitHub ? (
                <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Syncing GitHub" />
              ) : (
                <Icon name="refresh" size={15} color={colors.accent} />
              )}
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Sync
              </Text>
            </Pressable>
          </View>
        </View>

        {/* Bucket Filter Pills */}
        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          contentContainerStyle={{ gap: spacing.xs, paddingTop: 2 }}
        >
          {filterChips.map((chip) => {
            const active = bucketFilter === chip.id;
            return (
              <Pressable
                key={chip.id}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                onPress={() => setBucketFilter(chip.id)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  minHeight: 32,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.full,
                  backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : colors.borderSubtle,
                  opacity: pressed ? 0.8 : 1,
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
                  {chip.label}
                </Text>
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    {
                      color: active
                        ? colors.accent
                        : chip.count > 0 && chip.tone === 'success'
                          ? colors.success
                          : chip.count > 0 && chip.tone === 'danger'
                            ? colors.danger
                            : chip.count > 0 && chip.tone === 'warning'
                              ? colors.warning
                              : colors.textMuted,
                      fontWeight: '700',
                    },
                  ]}
                >
                  {chip.count}
                </Text>
              </Pressable>
            );
          })}
        </ScrollView>
      </View>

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
          <Icon name="check-circle" size={30} color={colors.success} />
          <Text style={[typography.headline, { color: colors.text }]}>
            {bucketFilter === 'all' ? 'Review queue is clear' : 'No PRs in this bucket'}
          </Text>
          <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
            {bucketFilter === 'all'
              ? scope === 'ready' && draftPrCount > 0
                ? `No non-draft reviews waiting. ${draftPrCount} draft ${draftPrCount === 1 ? 'PR is' : 'PRs are'} hidden under + Drafts.`
                : 'All ready pull requests are reviewed and up to date.'
              : 'Tap All above to view every item in the review queue.'}
          </Text>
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
  );
}
