import { useRouter } from 'expo-router';
import React, { useMemo } from 'react';
import {
  Pressable,
  RefreshControl,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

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
import type { WorkItem } from '@/types/bridge';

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
    items,
    locks,
    reviewSummaries,
    loading,
    refreshAll,
    activeProject,
    copyText,
  } = useBridgeStore();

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

  const heroTitle =
    needsYouItems.length === 0
      ? 'Nothing needs you'
      : needsYouItems.length === 1
        ? '1 thing needs you'
        : `${needsYouItems.length} things need you`;

  const heroSubtitle =
    needsYouItems.length === 0
      ? `${onlineAgents.length} online · ${runningItems.length} in flight${activeProject ? ` in ${activeProject.name}` : ''}`
      : 'Blocked items or changes requested need attention.';

  const findAgent = (id?: string | null) =>
    id ? agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()) : undefined;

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
          borderColor: needsYouItems.length > 0 ? colors.warningBorder : colors.border,
          padding: spacing.xl,
          gap: spacing.sm,
          boxShadow: colors.shadowCard,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
          <Icon
            name={needsYouItems.length > 0 ? 'alert' : 'check-circle'}
            size={22}
            color={needsYouItems.length > 0 ? colors.warning : colors.success}
          />
          <Text style={[typography.hero, { color: colors.text, flexShrink: 1 }]}>
            {heroTitle}
          </Text>
        </View>
        <Text style={[typography.body, { color: colors.textSecondary }]}>{heroSubtitle}</Text>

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
