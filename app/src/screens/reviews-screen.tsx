import { useRouter } from 'expo-router';
import React, { useMemo, useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  RefreshControl,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { Icon, type IconName } from '@/components/icon';
import { ReviewMarksRow } from '@/components/review-marks-row';
import { BUCKET_ORDER, PRIORITY_ORDER, shortSha } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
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

function fallbackSummary(item: WorkItem): ReviewSummary {
  const status =
    item.status === 'blocked'
      ? 'Needs Zane'
      : item.status === 'changes_requested'
        ? 'Changes requested'
        : item.status === 'approved'
          ? 'Ready to merge'
          : 'Waiting for reviewer';
  const bucket: ReviewBucket =
    item.status === 'blocked'
      ? 'needs_zane'
      : item.status === 'changes_requested'
        ? 'needs_author'
        : item.status === 'approved'
          ? 'ready'
          : 'needs_reviewer';
  return {
    review_status: status,
    review_bucket: bucket,
    review_marks: {
      neon: { state: 'waiting', label: 'Waiting', stale: false },
      tuppence: { state: 'waiting', label: 'Waiting', stale: false },
      checks: { state: 'none', label: 'No checks', stale: false },
    },
  };
}

export function ReviewsScreen() {
  const { colors } = useAppTheme();
  const router = useRouter();
  const {
    items,
    reviewSummaries,
    activeProjectSlug,
    loading,
    syncingGitHub,
    refreshAll,
    syncGitHub,
    copyText,
  } = useBridgeStore();

  const [filter, setFilter] = useState<'open' | 'all'>('open');

  const entries = useMemo(() => {
    return items
      .filter((item) => {
        if (activeProjectSlug && item.project_slug !== activeProjectSlug) return false;
        if (item.status === 'merged' || item.status === 'closed') return false;
        if (filter === 'open') {
          return (
            item.kind === 'pr' ||
            item.status === 'in_review' ||
            item.status === 'changes_requested' ||
            item.status === 'approved' ||
            item.status === 'blocked'
          );
        }
        return true;
      })
      .map((item) => ({
        item,
        summary: reviewSummaries[item.id] ?? fallbackSummary(item),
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
  }, [items, reviewSummaries, activeProjectSlug, filter]);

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
        gap: spacing.md,
        maxWidth: 960,
        width: '100%',
        alignSelf: 'center',
      }}
    >
      {/* Header Controls */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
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
          {(['open', 'all'] as const).map((mode) => {
            const active = filter === mode;
            return (
              <Pressable
                key={mode}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                onPress={() => setFilter(mode)}
                style={{
                  minHeight: 34,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  backgroundColor: active ? colors.accentSoft : 'transparent',
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : 'transparent',
                  justifyContent: 'center',
                }}
              >
                <Text
                  style={[
                    typography.subhead,
                    {
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '700' : '500',
                    },
                  ]}
                >
                  {mode === 'open' ? `PR Gate (${entries.length})` : 'All Active'}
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
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
            opacity: syncingGitHub ? 0.55 : pressed ? 0.78 : 1,
          })}
        >
          {syncingGitHub ? (
            <ActivityIndicator size="small" color={colors.accent} />
          ) : (
            <Icon name="refresh" size={15} color={colors.accent} />
          )}
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
            Sync PRs
          </Text>
        </Pressable>
      </View>

      {/* Review Gate List */}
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
          <Text style={[typography.headline, { color: colors.text }]}>Review queue is clear</Text>
          <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
            All synced pull requests are reviewed and up to date.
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
            const sha8 = shortSha(item.head_sha, 8);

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
                {/* Line 1: #1524 + Title (max 2 lines) + Right-edge 8-char SHA tap-to-copy */}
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

                  {sha8 ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Copy SHA ${sha8}`}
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
                </View>

                {/* Line 2: Server-computed plain-English outcome for exact head_sha */}
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                  <Icon name={bucketIcon(summary.review_bucket)} size={15} color={outcomeColor} />
                  <Text
                    style={[
                      typography.subhead,
                      { color: outcomeColor, fontWeight: '600', flex: 1 },
                    ]}
                  >
                    {summary.review_status}
                  </Text>
                </View>

                {/* Line 3: Fixed-order Neon · Tuppence · Checks marks (icon + word, muted old head) */}
                <ReviewMarksRow marks={summary.review_marks} />
              </Pressable>
            );
          })}
        </View>
      )}
    </ScrollView>
  );
}
