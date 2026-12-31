import { useRouter } from 'expo-router';
import React, { useMemo, useState } from 'react';
import { Modal, Pressable, ScrollView, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { ApprovalCard } from '@/components/approval-card';
import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { buildItemStatusMap, formatRelativeTime, itemNeedsOperator } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

export function NotificationBellButton({ size }: { size?: number } = {}) {
  const { colors } = useAppTheme();
  const buttonSize = size ?? MIN_TOUCH_TARGET;
  const isCompact = buttonSize < MIN_TOUCH_TARGET;
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const {
    activeProject,
    agents,
    approvals,
    caller,
    followedThreadIds,
    items,
    messages,
    resetSessionRoute,
    reviewSummaries,
    sessionRoutes,
    setActiveChannel,
    showToast,
    threads,
  } = useBridgeStore();
  const [open, setOpen] = useState(false);
  const [resumingRouteId, setResumingRouteId] = useState<string | null>(null);

  const projectSlug = activeProject?.slug;

  // Section 1: Needs you (ONLY these items drive the bell badge!)
  const pendingApprovals = useMemo(
    () =>
      approvals.filter(
        (a) => a.state === 'pending' && (!projectSlug || a.project_slug === projectSlug),
      ),
    [approvals, projectSlug],
  );

  const itemStatusById = useMemo(() => buildItemStatusMap(items), [items]);

  const needsYouItems = useMemo(
    () =>
      items.filter(
        (item) =>
          (!projectSlug || item.project_slug === projectSlug) &&
          itemNeedsOperator(item, reviewSummaries[item.id], itemStatusById),
      ),
    [items, projectSlug, reviewSummaries, itemStatusById],
  );

  const needsInputRoutes = useMemo(
    () =>
      sessionRoutes.filter(
        (r) => r.state === 'needs_input' && (!projectSlug || r.project_slug === projectSlug),
      ),
    [projectSlug, sessionRoutes],
  );

  const needsYouCount =
    pendingApprovals.length + needsYouItems.length + needsInputRoutes.length;

  // Section 2: Mentions & Followed (quiet, unbadged so chatter never inflates urgent count)
  const followedSet = useMemo(() => new Set(followedThreadIds), [followedThreadIds]);
  const myIdLower = caller?.agent_id?.toLowerCase() ?? '';

  const mentionsAndFollowed = useMemo(() => {
    return [...messages]
      .filter((m) => {
        if (projectSlug && m.project_slug !== projectSlug) return false;
        if (myIdLower && m.author_id.toLowerCase() === myIdLower) return false;
        const isMention =
          Boolean(myIdLower) &&
          m.mentions.some((h) => {
            const lower = h.toLowerCase();
            return lower === myIdLower || lower === 'all';
          });
        const isFollowedThread =
          m.channel.startsWith('thread:') && followedSet.has(m.channel.slice(7));
        return isMention || isFollowedThread;
      })
      .sort((a, b) => b.seq - a.seq)
      .slice(0, 15);
  }, [followedSet, messages, myIdLower, projectSlug]);

  const jumpToChannelOrThread = (channel: string) => {
    setOpen(false);
    if (channel.startsWith('thread:')) {
      router.push(`/thread/${encodeURIComponent(channel.slice(7))}`);
    } else if (channel.startsWith('item:')) {
      router.push(`/item/${encodeURIComponent(channel.slice(5))}`);
    } else if (channel.startsWith('channel:')) {
      setActiveChannel(channel.slice(8));
      router.replace('/chat');
    } else {
      setActiveChannel(channel);
      router.replace('/chat');
    }
  };

  const labelForChannel = (channel: string): string => {
    if (channel.startsWith('thread:')) {
      const tid = channel.slice(7);
      const found = threads.find((t) => t.id === tid);
      return found ? `"${found.title}"` : `Thread ${tid.slice(0, 8)}`;
    }
    if (channel.startsWith('item:')) {
      const iid = channel.slice(5);
      const found = items.find((it) => it.id === iid);
      return found ? (found.pr_number ? `PR #${found.pr_number}` : `"${found.title}"`) : `Item ${iid.slice(0, 8)}`;
    }
    if (channel.startsWith('pr:')) {
      return `PR #${channel.slice(3)}`;
    }
    if (channel.startsWith('channel:')) {
      return `#${channel.slice(8)}`;
    }
    return `#${channel}`;
  };

  const agentDisplayName = (agentId: string): string => {
    const found = agents.find((a) => a.agent_id.toLowerCase() === agentId.toLowerCase());
    return found?.display_name || agentId;
  };

  const handleResumeRoute = async (routeId: string) => {
    if (resumingRouteId) return;
    setResumingRouteId(routeId);
    try {
      await resetSessionRoute(routeId);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to resume session', 'danger');
    } finally {
      setResumingRouteId(null);
    }
  };

  return (
    <>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={
          needsYouCount > 0 ? `Notifications (${needsYouCount} need you)` : 'Notifications'
        }
        hitSlop={isCompact ? 4 : undefined}
        onPress={() => setOpen(true)}
        style={({ pressed }) => ({
          width: buttonSize,
          height: buttonSize,
          flexShrink: 0,
          alignItems: 'center',
          justifyContent: 'center',
          borderRadius: radius.full,
          backgroundColor: colors.surfaceRaised,
          borderWidth: 1,
          borderColor: needsYouCount > 0 ? colors.warningBorder : colors.border,
          opacity: pressed ? 0.75 : 1,
          position: 'relative',
        })}
      >
        <Icon
          name="bell"
          size={isCompact ? 16 : 18}
          color={needsYouCount > 0 ? colors.warning : colors.textSecondary}
          filled={needsYouCount > 0}
        />
        {needsYouCount > 0 ? (
          <View
            style={{
              position: 'absolute',
              top: isCompact ? 1 : 4,
              right: isCompact ? 1 : 4,
              minWidth: isCompact ? 16 : 17,
              height: isCompact ? 16 : 17,
              borderRadius: isCompact ? 8 : 9,
              backgroundColor: colors.danger,
              alignItems: 'center',
              justifyContent: 'center',
              paddingHorizontal: 4,
            }}
          >
            <Text style={[typography.tabular, { color: colors.onAccent, fontSize: 10, fontWeight: '700' }]}>
              {needsYouCount > 99 ? '99+' : needsYouCount}
            </Text>
          </View>
        ) : null}
      </Pressable>

      <Modal
        visible={open}
        transparent
        animationType="fade"
        onRequestClose={() => setOpen(false)}
      >
        <Pressable
          onPress={() => setOpen(false)}
          style={{
            flex: 1,
            backgroundColor: 'rgba(0,0,0,0.52)',
            justifyContent: 'flex-end',
            alignItems: 'center',
            paddingTop: insets.top + 32,
          }}
        >
          <Pressable
            onPress={(e) => e.stopPropagation()}
            style={{
              width: '100%',
              maxWidth: 620,
              maxHeight: '85%',
              backgroundColor: colors.surface,
              borderTopLeftRadius: radius.lg,
              borderTopRightRadius: radius.lg,
              borderWidth: 1,
              borderColor: colors.border,
              paddingBottom: Math.max(insets.bottom, spacing.lg),
              overflow: 'hidden',
            }}
          >
            {/* Sheet Header */}
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                paddingHorizontal: spacing.lg,
                paddingVertical: spacing.md,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                <Icon name="bell" size={18} color={colors.accent} filled />
                <Text style={[typography.title, { color: colors.text }]}>Notifications</Text>
                {needsYouCount > 0 ? (
                  <Badge label={`${needsYouCount} needs you`} tone="warning" />
                ) : null}
              </View>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close notifications"
                onPress={() => setOpen(false)}
                style={{
                  minWidth: 36,
                  minHeight: 36,
                  alignItems: 'center',
                  justifyContent: 'center',
                  borderRadius: radius.full,
                  backgroundColor: colors.surfaceRaised,
                }}
              >
                <Icon name="close" size={16} color={colors.textSecondary} />
              </Pressable>
            </View>

            <ScrollView
              contentContainerStyle={{
                padding: spacing.lg,
                gap: spacing.xl,
              }}
            >
              {/* Section 1: Needs You (badged) */}
              <View style={{ gap: spacing.sm }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
                  <Text style={[typography.sectionTitle, { color: needsYouCount > 0 ? colors.warning : colors.textMuted }]}>
                    Needs you
                  </Text>
                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                    {needsYouCount}
                  </Text>
                </View>

                {needsYouCount === 0 ? (
                  <View
                    style={{
                      backgroundColor: colors.surfaceRaised,
                      borderRadius: radius.md,
                      padding: spacing.md,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                    }}
                  >
                    <Text style={[typography.subhead, { color: colors.textMuted }]}>
                      All clear — no pending decisions, blockers, or stalled sessions.
                    </Text>
                  </View>
                ) : (
                  <View style={{ gap: spacing.sm }}>
                    {pendingApprovals.map((apr) => (
                      <ApprovalCard
                        key={apr.id}
                        approval={apr}
                        compact
                        onNavigate={() => jumpToChannelOrThread(apr.channel)}
                      />
                    ))}

                    {needsInputRoutes.map((route) => {
                      const agentLabel = agentDisplayName(route.agent_id);
                      const scopeLabel = labelForChannel(route.scope_key);
                      const canResume =
                        caller?.role === 'admin' ||
                        (caller?.agent_id &&
                          caller.agent_id.toLowerCase() === route.agent_id.toLowerCase());
                      const busy = resumingRouteId === route.id;
                      return (
                        <Pressable
                          key={route.id}
                          onPress={() => jumpToChannelOrThread(route.reply_channel)}
                          style={{
                            backgroundColor: colors.surfaceRaised,
                            borderRadius: radius.md,
                            borderWidth: 1,
                            borderColor: colors.warningBorder,
                            padding: spacing.md,
                            gap: spacing.xs,
                          }}
                        >
                          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                            <Text numberOfLines={2} style={[typography.headline, { color: colors.text, flex: 1 }]}>
                              {`${agentLabel} paused on ${scopeLabel}`}
                            </Text>
                            <Badge label="Needs input" tone="warning" />
                          </View>
                          {route.last_error ? (
                            <Text numberOfLines={2} style={[typography.caption, { color: colors.textSecondary }]}>
                              {route.last_error}
                            </Text>
                          ) : null}
                          {canResume ? (
                            <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', marginTop: 2 }}>
                              <Text style={[typography.caption, { color: colors.textMuted }]}>
                                Tap card to open thread
                              </Text>
                              <Pressable
                                accessibilityRole="button"
                                accessibilityLabel={`Resume ${agentLabel}`}
                                disabled={busy}
                                onPress={(e) => {
                                  e.stopPropagation?.();
                                  void handleResumeRoute(route.id);
                                }}
                                style={({ pressed }) => ({
                                  paddingHorizontal: spacing.md,
                                  paddingVertical: 6,
                                  borderRadius: radius.sm,
                                  backgroundColor: pressed ? colors.accent : colors.accentSoft,
                                  borderWidth: 1,
                                  borderColor: colors.accentBorder,
                                  opacity: busy ? 0.55 : 1,
                                })}
                              >
                                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                                  {busy ? 'Resuming…' : 'Resume'}
                                </Text>
                              </Pressable>
                            </View>
                          ) : null}
                        </Pressable>
                      );
                    })}

                    {needsYouItems.map((item) => (
                      <Pressable
                        key={item.id}
                        onPress={() => {
                          setOpen(false);
                          router.push(`/item/${encodeURIComponent(item.id)}`);
                        }}
                        style={{
                          backgroundColor: colors.surfaceRaised,
                          borderRadius: radius.md,
                          borderWidth: 1,
                          borderColor: colors.border,
                          padding: spacing.md,
                          gap: 4,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                          <Text numberOfLines={1} style={[typography.headline, { color: colors.text, flex: 1 }]}>
                            {item.pr_number ? `#${item.pr_number} ${item.title}` : item.title}
                          </Text>
                          <Badge label={item.status.replace('_', ' ')} tone="warning" />
                        </View>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {`${item.author_id} · ${formatRelativeTime(item.updated_at)}`}
                        </Text>
                      </Pressable>
                    ))}
                  </View>
                )}
              </View>

              {/* Section 2: Mentions & Followed (unbadged / quiet) */}
              <View style={{ gap: spacing.sm }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
                  <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                    Mentions &amp; Followed
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {`${followedThreadIds.length} followed`}
                  </Text>
                </View>

                {mentionsAndFollowed.length === 0 ? (
                  <View
                    style={{
                      backgroundColor: colors.surfaceRaised,
                      borderRadius: radius.md,
                      padding: spacing.md,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                    }}
                  >
                    <Text style={[typography.subhead, { color: colors.textMuted }]}>
                      Recent @mentions and replies in threads you follow will appear here.
                    </Text>
                  </View>
                ) : (
                  <View
                    style={{
                      backgroundColor: colors.surfaceRaised,
                      borderRadius: radius.md,
                      borderWidth: 1,
                      borderColor: colors.border,
                      overflow: 'hidden',
                    }}
                  >
                    {mentionsAndFollowed.map((msg, idx) => (
                      <Pressable
                        key={msg.seq}
                        onPress={() => jumpToChannelOrThread(msg.channel)}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.md,
                          paddingVertical: spacing.sm,
                          borderTopWidth: idx === 0 ? 0 : 1,
                          borderTopColor: colors.borderSubtle,
                          backgroundColor: pressed ? colors.canvas : 'transparent',
                          gap: 3,
                        })}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                          <Text numberOfLines={1} style={[typography.caption, { color: colors.accent, fontWeight: '600', flex: 1 }]}>
                            {`${msg.author_display || msg.author_id} · ${labelForChannel(msg.channel)}`}
                          </Text>
                          <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                            {formatRelativeTime(msg.created_at)}
                          </Text>
                        </View>
                        <Text numberOfLines={2} style={[typography.subhead, { color: colors.textSecondary }]}>
                          {msg.body}
                        </Text>
                      </Pressable>
                    ))}
                  </View>
                )}
              </View>
            </ScrollView>
          </Pressable>
        </Pressable>
      </Modal>
    </>
  );
}
