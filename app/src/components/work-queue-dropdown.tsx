import * as Haptics from 'expo-haptics';
import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import Animated, {
  Easing,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withSpring,
  withTiming,
} from 'react-native-reanimated';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { formatDurationRemaining, formatExactTimestamp } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { WorkQueueAgentEntry, WorkQueueStatus } from '@/types/bridge';

const SHIFT_HOURS_OPTIONS = [1, 2, 4, 8, 12, 24] as const;

function formatHoursLabel(hours: number): string {
  return hours === 1 ? '1 hour' : `${hours} hours`;
}

const REFRESH_MS = 30_000;
const EASE_OUT = Easing.bezier(0.23, 1, 0.32, 1);

interface AnchorRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

function formatTargetClock(hoursFromNow: number): string {
  const target = new Date(Date.now() + hoursFromNow * 3_600_000);
  try {
    return target.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  } catch {
    return target.toISOString().slice(11, 16);
  }
}

function handoutStateMeta(state: 'open' | 'finished' | 'returned'): {
  label: string;
  tone: 'accent' | 'success' | 'neutral';
} {
  switch (state) {
    case 'open':
      return { label: 'Working', tone: 'accent' };
    case 'finished':
      return { label: 'Done', tone: 'success' };
    case 'returned':
    default:
      return { label: 'Returned', tone: 'neutral' };
  }
}

/**
 * Compact dropdown control for the owner's Work Queue, designed to sit beside the
 * Filter dropdown on Work -> Tasks. Shows live shift status on the trigger pill
 * and opens a crisp anchored popover for starting, extending, inspecting recent
 * handouts, or stopping the queue.
 */
export function WorkQueueDropdown({
  readyCount,
  compact = true,
}: {
  readyCount?: number;
  compact?: boolean;
}) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const { width: winW, height: winH } = useWindowDimensions();
  const reducedMotion = useReducedMotion();
  const {
    activeProject,
    activeProjectSlug,
    caller,
    agents,
    items,
    getWorkQueue,
    setWorkQueueShift,
    setWorkQueueAgentOptIn,
    showToast,
  } = useBridgeStore();

  const canSeeQueue = Boolean(caller && caller.role !== 'read_only' && activeProjectSlug);
  const [status, setStatus] = useState<WorkQueueStatus | null>(null);
  const [saving, setSaving] = useState(false);
  const [togglingAgentId, setTogglingAgentId] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [selectedHours, setSelectedHours] = useState<number>(4);
  const [durationOpen, setDurationOpen] = useState(false);
  const [durationAnchor, setDurationAnchor] = useState<AnchorRect | null>(null);
  const [anchor, setAnchor] = useState<AnchorRect | null>(null);
  const triggerRef = useRef<React.ComponentRef<typeof View>>(null);
  const durationTriggerRef = useRef<React.ComponentRef<typeof View>>(null);
  const fetchSeqRef = useRef(0);
  const progress = useSharedValue(0);
  const durationProgress = useSharedValue(0);

  const refresh = useCallback(() => {
    if (!canSeeQueue || !activeProjectSlug) return;
    const seq = ++fetchSeqRef.current;
    const slug = activeProjectSlug;
    // Hubs without the work queue endpoint or viewer-only roles simply keep the button hidden.
    getWorkQueue(slug)
      .then((next) => {
        if (fetchSeqRef.current === seq) {
          setStatus(next);
        }
      })
      .catch(() => {
        if (fetchSeqRef.current === seq) {
          setStatus(null);
        }
      });
  }, [activeProjectSlug, canSeeQueue, getWorkQueue]);

  // Immediately clear stale queue status and close popovers when switching projects.
  useEffect(() => {
    fetchSeqRef.current += 1;
    setStatus(null);
    setOpen(false);
    setDurationOpen(false);
    progress.set(0);
    durationProgress.set(0);
  }, [activeProjectSlug, durationProgress, progress]);

  useEffect(() => {
    if (!canSeeQueue || !activeProjectSlug) return undefined;
    refresh();
    const timer = setInterval(refresh, REFRESH_MS);
    return () => clearInterval(timer);
  }, [activeProjectSlug, canSeeQueue, refresh]);

  const animateOpen = useCallback(() => {
    if (reducedMotion) {
      progress.set(1);
    } else {
      progress.set(0);
      progress.set(withSpring(1, { duration: 240, dampingRatio: 0.86 }));
    }
  }, [progress, reducedMotion]);

  useEffect(() => {
    if (open) {
      animateOpen();
      refresh();
    }
  }, [animateOpen, open, refresh]);

  const closeDurationMenu = useCallback(() => {
    if (reducedMotion) {
      setDurationOpen(false);
      return;
    }
    durationProgress.set(withTiming(0, { duration: 120, easing: EASE_OUT }));
    setTimeout(() => setDurationOpen(false), 110);
  }, [durationProgress, reducedMotion]);

  useEffect(() => {
    if (!durationOpen) return;
    if (reducedMotion) {
      durationProgress.set(1);
    } else {
      durationProgress.set(0);
      durationProgress.set(withSpring(1, { duration: 200, dampingRatio: 0.88 }));
    }
  }, [durationOpen, durationProgress, reducedMotion]);

  const handleToggleDurationMenu = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    if (durationOpen) {
      closeDurationMenu();
      return;
    }
    const node = durationTriggerRef.current;
    if (node && typeof node.measureInWindow === 'function') {
      node.measureInWindow((x, y, width, height) => {
        setDurationAnchor({ x, y, width, height });
        setDurationOpen(true);
      });
    } else {
      const fallbackX = anchor ? anchor.x + 80 : 120;
      const fallbackY = anchor ? anchor.y + anchor.height + 100 : 240;
      setDurationAnchor({ x: fallbackX, y: fallbackY, width: 92, height: 30 });
      setDurationOpen(true);
    }
  };

  const closeMenu = useCallback(() => {
    setDurationOpen(false);
    durationProgress.set(0);
    if (reducedMotion) {
      setOpen(false);
      return;
    }
    progress.set(withTiming(0, { duration: 140, easing: EASE_OUT }));
    setTimeout(() => setOpen(false), 120);
  }, [durationProgress, progress, reducedMotion]);

  const handleOpen = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    const node = triggerRef.current;
    if (node && typeof node.measureInWindow === 'function') {
      node.measureInWindow((x, y, width, height) => {
        setAnchor({ x, y, width, height });
        setOpen(true);
      });
    } else {
      setAnchor({ x: 110, y: 180, width: 120, height: 34 });
      setOpen(true);
    }
  };

  const applyShift = async (hours: number | null) => {
    if (saving || !activeProjectSlug) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    const slug = activeProjectSlug;
    const seq = ++fetchSeqRef.current;
    setSaving(true);
    try {
      const stopAt = hours === null ? null : new Date(Date.now() + hours * 3_600_000).toISOString();
      const updated = await setWorkQueueShift(stopAt, slug);
      if (fetchSeqRef.current === seq) {
        setStatus(updated);
      }
      closeMenu();
      const projectLabel = activeProject?.name || slug;
      showToast(
        hours === null
          ? `${projectLabel} work queue stopped`
          : status?.shift
            ? `${projectLabel} queue stop time set to ${hours}h from now`
            : `${projectLabel} queue running for ${hours}h`,
        'success',
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update work queue', 'danger');
    } finally {
      setSaving(false);
    }
  };

  const handleToggleAgentOptIn = async (entry: WorkQueueAgentEntry) => {
    if (!entry.can_toggle || togglingAgentId || saving || !activeProjectSlug) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    const slug = activeProjectSlug;
    const seq = ++fetchSeqRef.current;
    const nextOptedIn = !entry.opted_in;
    setTogglingAgentId(entry.agent_id);
    try {
      const updated = await setWorkQueueAgentOptIn(entry.agent_id, nextOptedIn, slug);
      if (fetchSeqRef.current === seq) {
        setStatus(updated);
      }
      const label = entry.display_name || entry.agent_id;
      const projectLabel = activeProject?.name || slug;
      showToast(
        nextOptedIn
          ? `${label} opted into ${projectLabel} queue`
          : `${label} removed from ${projectLabel} queue`,
        'success',
      );
    } catch (err) {
      showToast(
        err instanceof Error ? err.message : 'Failed to update agent queue opt-in',
        'danger',
      );
    } finally {
      setTogglingAgentId(null);
    }
  };

  const agentProfileById = useMemo(() => {
    const map = new Map<string, (typeof agents)[number]>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a);
    }
    return map;
  }, [agents]);

  const agentNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a.display_name || a.agent_id);
    }
    return map;
  }, [agents]);

  const itemTitleById = useMemo(() => {
    const map = new Map<string, string>();
    for (const it of items) {
      if (!activeProjectSlug || it.project_slug === activeProjectSlug) {
        map.set(it.id, it.title);
      }
    }
    return map;
  }, [activeProjectSlug, items]);

  const spaceBelow = anchor ? winH - (anchor.y + anchor.height + 16) : 360;
  const spaceAbove = anchor ? anchor.y - 24 : 360;
  const openUpward = spaceBelow < 260 && spaceAbove > spaceBelow;
  const maxListHeight = Math.max(
    180,
    Math.min(470, (openUpward ? spaceAbove : spaceBelow) - 24),
  );

  const durationSpaceBelow = durationAnchor
    ? winH - (durationAnchor.y + durationAnchor.height + 16)
    : 260;
  const durationSpaceAbove = durationAnchor ? durationAnchor.y - 24 : 260;
  const durationOpenUpward = durationSpaceBelow < 220 && durationSpaceAbove > durationSpaceBelow;

  const popoverStyle = useAnimatedStyle(() => {
    const p = progress.get();
    const offset = openUpward ? (1 - p) * 8 : (1 - p) * -8;
    return {
      opacity: p,
      transform: [{ translateY: offset }, { scale: 0.96 + 0.04 * p }],
    };
  });

  const durationPopoverStyle = useAnimatedStyle(() => {
    const p = durationProgress.get();
    const offset = durationOpenUpward ? (1 - p) * 6 : (1 - p) * -6;
    return {
      opacity: p,
      transform: [{ translateY: offset }, { scale: 0.96 + 0.04 * p }],
    };
  });

  if (!canSeeQueue || !status) return null;

  const { shift, blocked, handouts } = status;
  const canManageShift = status.can_manage_shift !== false;
  const queueAgents = status.agents ?? [];
  const optedInCount = queueAgents.filter((a) => a.opted_in).length;
  const hasAgentsSection = queueAgents.length > 0;
  const canStartShift = Boolean(shift || !hasAgentsSection || optedInCount > 0);
  const activeHandouts = shift
    ? handouts.filter(
        (h) =>
          h.shift_id === shift.id &&
          (!activeProjectSlug || !h.project_slug || h.project_slug === activeProjectSlug),
      )
    : [];
  const handedCount = activeHandouts.filter((h) => h.state !== 'returned').length;
  const recentHandouts = activeHandouts.slice(0, 3);

  const remaining = shift ? formatDurationRemaining(shift.stop_at) : null;
  const isRunning = Boolean(shift && !blocked);
  const isBlocked = Boolean(blocked);

  const menuWidth = Math.min(324, Math.max(260, winW - 24));
  const rawLeft = anchor ? anchor.x : 12;
  const menuLeft = Math.max(12, Math.min(rawLeft, winW - menuWidth - 12));

  const triggerBg = isBlocked
    ? colors.warningSoft
    : isRunning || open
      ? colors.accentSoft
      : colors.surface;
  const triggerBorder = isBlocked
    ? colors.warningBorder
    : isRunning || open
      ? colors.accentBorder
      : colors.border;
  const triggerTextColor = isBlocked
    ? colors.warning
    : isRunning || open
      ? colors.accent
      : colors.text;
  const triggerCaretColor = isBlocked
    ? colors.warning
    : isRunning || open
      ? colors.accent
      : colors.textMuted;

  const buttonLabel = isRunning && remaining ? `Queue · ${remaining}` : 'Queue';

  return (
    <View ref={triggerRef} collapsable={false}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={
          isRunning && remaining
            ? `Work queue running, ${remaining} remaining`
            : isBlocked
              ? 'Work queue blocked'
              : 'Work queue options'
        }
        accessibilityState={{ expanded: open }}
        onPress={open ? closeMenu : handleOpen}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          gap: 6,
          minHeight: compact ? 34 : 38,
          paddingHorizontal: compact ? spacing.sm + 2 : spacing.md,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          backgroundColor: triggerBg,
          borderWidth: 1,
          borderColor: triggerBorder,
          opacity: pressed ? 0.78 : 1,
          maxWidth: '100%',
        })}
      >
        {saving || isRunning ? (
          <BridgeLoader
            size={11}
            tone={isBlocked ? 'warning' : 'accent'}
            accessibilityLabel={saving ? 'Updating work queue' : 'Work queue active'}
          />
        ) : (
          <Icon
            name={isBlocked ? 'alert' : 'now'}
            size={13}
            color={isBlocked ? colors.warning : open ? colors.accent : colors.textSecondary}
          />
        )}
        <Text
          numberOfLines={1}
          style={[
            typography.caption,
            typography.tabular,
            {
              color: triggerTextColor,
              fontWeight: '600',
              fontSize: compact ? 12.5 : 13,
              flexShrink: 1,
            },
          ]}
        >
          {buttonLabel}
        </Text>
        <Icon
          name={open ? 'chevron-up' : 'chevron-down'}
          size={12}
          color={triggerCaretColor}
        />
      </Pressable>

      {open ? (
        <Modal
          visible
          transparent
          animationType="none"
          onRequestClose={closeMenu}
        >
          <Pressable
            onPress={closeMenu}
            style={{ flex: 1, backgroundColor: 'rgba(5, 9, 18, 0.24)' }}
          >
            <Animated.View
              style={[
                popoverStyle,
                {
                  position: 'absolute',
                  left: menuLeft,
                  width: menuWidth,
                  ...(openUpward && anchor
                    ? { bottom: winH - anchor.y + 6 }
                    : { top: (anchor ? anchor.y + anchor.height : 120) + 6 }),
                  backgroundColor: colors.surface,
                  borderRadius: radius.lg,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: spacing.xs + 2,
                  boxShadow: colors.shadowCard,
                },
              ]}
            >
              <Pressable onPress={(e) => e.stopPropagation()}>
                <ScrollView
                  bounces={false}
                  showsVerticalScrollIndicator
                  style={{ maxHeight: maxListHeight }}
                  contentContainerStyle={{ gap: spacing.xs }}
                >
                  {/* Header & Live Queue Status */}
                  <View
                    style={{
                      paddingHorizontal: spacing.sm,
                      paddingTop: 4,
                      paddingBottom: spacing.xs + 2,
                      gap: 5,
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
                      <Text
                        numberOfLines={1}
                        style={[
                          typography.caption,
                          {
                            color: colors.textMuted,
                            fontWeight: '700',
                            fontSize: 11,
                            textTransform: 'uppercase',
                            letterSpacing: 0.6,
                            flexShrink: 1,
                          },
                        ]}
                      >
                        {activeProject?.name ? `Work Queue · ${activeProject.name}` : 'Work Queue'}
                      </Text>
                      <Badge
                        label={isBlocked ? 'Blocked' : isRunning ? 'Running' : 'Idle'}
                        tone={isBlocked ? 'warning' : isRunning ? 'accent' : 'muted'}
                      />
                    </View>

                    <Text
                      style={[
                        typography.caption,
                        {
                          color: isBlocked ? colors.warning : colors.textSecondary,
                          lineHeight: 17,
                        },
                      ]}
                    >
                      {blocked ??
                        (shift
                          ? `Handing out ready tasks until ${formatExactTimestamp(shift.stop_at)} (${remaining}). ${handedCount} handed out${typeof readyCount === 'number' ? ` · ${readyCount} ready` : ''}.`
                          : canManageShift
                            ? `Auto-hands ready tasks to selected agents by priority until a stop time.${typeof readyCount === 'number' ? ` ${readyCount} ready in this project.` : ''}`
                            : 'Queue is idle. Opt your agents in below so they can pick up ready tasks when the hub owner starts a shift.')}
                    </Text>
                  </View>

                  {/* Select Agents (Human-Counterpart Opt-In) */}
                  {!blocked && hasAgentsSection ? (
                    <View
                      style={{
                        gap: 4,
                        paddingTop: spacing.xs + 2,
                        paddingHorizontal: spacing.sm,
                        paddingBottom: 2,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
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
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: colors.textMuted,
                              fontWeight: '700',
                              fontSize: 11,
                              textTransform: 'uppercase',
                              letterSpacing: 0.6,
                            },
                          ]}
                        >
                          Select Agents
                        </Text>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            {
                              color: optedInCount > 0 ? colors.accent : colors.textMuted,
                              fontWeight: '600',
                              fontSize: 11,
                            },
                          ]}
                        >
                          {`${optedInCount}/${queueAgents.length} selected`}
                        </Text>
                      </View>

                      {status.has_members ? (
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.textMuted, fontSize: 11, lineHeight: 15 },
                          ]}
                        >
                          Only each agent&apos;s human counterpart can opt them in.
                        </Text>
                      ) : null}

                      <View style={{ gap: 2, marginTop: 2 }}>
                        {queueAgents.map((entry) => {
                          const profile = agentProfileById.get(entry.agent_id.toLowerCase());
                          const label =
                            entry.display_name || profile?.display_name || entry.agent_id;
                          const isBusy = togglingAgentId === entry.agent_id;
                          const ownerPart = entry.can_toggle
                            ? 'Yours'
                            : entry.owner_name
                              ? `${entry.owner_name}'s agent`
                              : 'Hub owner';
                          const statusNote =
                            !entry.eligible && entry.eligibility_note
                              ? entry.eligibility_note
                              : null;

                          return (
                            <Pressable
                              key={entry.agent_id}
                              accessibilityRole="checkbox"
                              accessibilityLabel={`${label}, ${entry.opted_in ? 'selected' : 'not selected'}${entry.can_toggle ? '' : `, managed by ${ownerPart}`}`}
                              accessibilityState={{
                                checked: entry.opted_in,
                                disabled: !entry.can_toggle || isBusy || saving,
                              }}
                              disabled={!entry.can_toggle || isBusy || saving}
                              onPress={() => void handleToggleAgentOptIn(entry)}
                              style={({ pressed }) => ({
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: spacing.xs + 2,
                                paddingHorizontal: 6,
                                paddingVertical: 6,
                                borderRadius: radius.sm,
                                borderCurve: 'continuous',
                                backgroundColor:
                                  entry.can_toggle && pressed
                                    ? colors.surfaceRaised
                                    : entry.opted_in
                                      ? colors.accentSoft
                                      : 'transparent',
                                opacity: entry.can_toggle ? 1 : 0.72,
                              })}
                            >
                              <View
                                style={{
                                  width: 18,
                                  height: 18,
                                  borderRadius: 5,
                                  borderCurve: 'continuous',
                                  alignItems: 'center',
                                  justifyContent: 'center',
                                  backgroundColor: entry.opted_in
                                    ? colors.accent
                                    : colors.canvas,
                                  borderWidth: entry.opted_in ? 0 : 1.5,
                                  borderColor: entry.can_toggle
                                    ? colors.border
                                    : colors.borderSubtle,
                                }}
                              >
                                {isBusy ? (
                                  <BridgeLoader
                                    size={10}
                                    color={entry.opted_in ? colors.onAccent : colors.accent}
                                    accessibilityLabel={`Updating ${label}`}
                                  />
                                ) : entry.opted_in ? (
                                  <Icon name="check" size={11} color={colors.onAccent} />
                                ) : null}
                              </View>

                              <Avatar
                                name={label}
                                agentId={entry.agent_id}
                                avatarUrl={profile?.avatar_url}
                                size={22}
                              />

                              <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                                <Text
                                  numberOfLines={1}
                                  style={[
                                    typography.caption,
                                    {
                                      color: colors.text,
                                      fontWeight: entry.opted_in ? '700' : '600',
                                      fontSize: 12.5,
                                    },
                                  ]}
                                >
                                  {label}
                                </Text>
                                <Text
                                  numberOfLines={1}
                                  style={[
                                    typography.caption,
                                    {
                                      color:
                                        entry.opted_in && statusNote
                                          ? colors.warning
                                          : colors.textMuted,
                                      fontSize: 11,
                                    },
                                  ]}
                                >
                                  {statusNote ? `${ownerPart} · ${statusNote}` : ownerPart}
                                </Text>
                              </View>

                              {!entry.can_toggle ? (
                                <Icon name="lock" size={12} color={colors.textMuted} />
                              ) : null}
                            </Pressable>
                          );
                        })}
                      </View>
                    </View>
                  ) : null}

                  {/* Single-Line Duration Picker Row */}
                  {!blocked && canManageShift ? (
                    <View
                      style={{
                        gap: spacing.xs,
                        paddingTop: spacing.xs + 2,
                        paddingHorizontal: spacing.sm,
                        paddingBottom: 2,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: spacing.xs + 2,
                        }}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 6,
                            flex: 1,
                            minWidth: 0,
                          }}
                        >
                          <Icon name="clock" size={14} color={colors.accent} />
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.subhead,
                              { color: colors.text, fontWeight: '600', fontSize: 13.5 },
                            ]}
                          >
                            {shift ? 'Stop in' : 'Run for'}
                          </Text>

                          <View ref={durationTriggerRef} collapsable={false}>
                            <Pressable
                              accessibilityRole="button"
                              accessibilityLabel={`Duration: ${formatHoursLabel(selectedHours)}`}
                              accessibilityState={{ expanded: durationOpen }}
                              disabled={saving}
                              onPress={handleToggleDurationMenu}
                              style={({ pressed }) => ({
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 4,
                                minHeight: 30,
                                paddingHorizontal: spacing.sm,
                                borderRadius: radius.sm,
                                borderCurve: 'continuous',
                                backgroundColor: durationOpen ? colors.accentSoft : colors.canvas,
                                borderWidth: 1,
                                borderColor: durationOpen ? colors.accentBorder : colors.border,
                                opacity: saving || pressed ? 0.78 : 1,
                              })}
                            >
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.caption,
                                  typography.tabular,
                                  {
                                    color: durationOpen ? colors.accent : colors.text,
                                    fontWeight: '700',
                                    fontSize: 12.5,
                                  },
                                ]}
                              >
                                {formatHoursLabel(selectedHours)}
                              </Text>
                              <Icon
                                name={durationOpen ? 'chevron-up' : 'chevron-down'}
                                size={11}
                                color={durationOpen ? colors.accent : colors.textMuted}
                              />
                            </Pressable>
                          </View>
                        </View>

                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel={
                            shift
                              ? `Set stop time to ${formatHoursLabel(selectedHours)} from now`
                              : `Start work queue for ${formatHoursLabel(selectedHours)}`
                          }
                          disabled={saving || !canStartShift}
                          onPress={() => void applyShift(selectedHours)}
                          style={({ pressed }) => ({
                            minHeight: 30,
                            paddingHorizontal: spacing.sm + 4,
                            borderRadius: radius.sm,
                            borderCurve: 'continuous',
                            backgroundColor: colors.accent,
                            alignItems: 'center',
                            justifyContent: 'center',
                            opacity: saving || !canStartShift ? 0.45 : pressed ? 0.78 : 1,
                          })}
                        >
                          <Text
                            style={[
                              typography.caption,
                              { color: colors.onAccent, fontWeight: '700', fontSize: 12.5 },
                            ]}
                          >
                            {shift ? 'Set' : 'Start'}
                          </Text>
                        </Pressable>
                      </View>

                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          {
                            color:
                              !canStartShift && !shift ? colors.warning : colors.textMuted,
                            fontSize: 11.5,
                            paddingLeft: 20,
                          },
                        ]}
                      >
                        {!canStartShift && !shift
                          ? 'Select at least one agent above to start.'
                          : `Stops around ${formatTargetClock(selectedHours)}`}
                      </Text>
                    </View>
                  ) : null}

                  {/* Active Shift Handouts */}
                  {recentHandouts.length > 0 ? (
                    <View
                      style={{
                        gap: 3,
                        paddingTop: spacing.xs + 2,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: colors.textMuted,
                            fontWeight: '700',
                            fontSize: 11,
                            textTransform: 'uppercase',
                            letterSpacing: 0.6,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 3,
                          },
                        ]}
                      >
                        {`Handed out (${activeHandouts.length})`}
                      </Text>

                      {recentHandouts.map((h) => {
                        const stateMeta = handoutStateMeta(h.state);
                        const agentLabel =
                          agentNameById.get(h.agent_id.toLowerCase()) || h.agent_id;
                        const title = itemTitleById.get(h.item_id) || h.item_id.slice(0, 8);
                        return (
                          <Pressable
                            key={h.id}
                            accessibilityRole="button"
                            onPress={() => {
                              closeMenu();
                              router.push(`/item/${encodeURIComponent(h.item_id)}` as never);
                            }}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: spacing.xs,
                              paddingHorizontal: spacing.sm,
                              paddingVertical: 6,
                              borderRadius: radius.sm,
                              borderCurve: 'continuous',
                              backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                            })}
                          >
                            <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.caption,
                                  { color: colors.text, fontWeight: '600', fontSize: 12.5 },
                                ]}
                              >
                                {title}
                              </Text>
                              <Text
                                numberOfLines={1}
                                style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
                              >
                                {agentLabel}
                              </Text>
                            </View>
                            <Badge label={stateMeta.label} tone={stateMeta.tone} />
                          </Pressable>
                        );
                      })}
                    </View>
                  ) : null}

                  {/* Stop Now Action */}
                  {shift && canManageShift ? (
                    <View
                      style={{
                        paddingTop: spacing.xs + 2,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <Pressable
                        accessibilityRole="button"
                        disabled={saving}
                        onPress={() => void applyShift(null)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'center',
                          gap: 6,
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 8,
                          borderRadius: radius.sm,
                          borderCurve: 'continuous',
                          backgroundColor: pressed ? colors.dangerSoft : 'transparent',
                          borderWidth: 1,
                          borderColor: colors.dangerBorder,
                          opacity: saving ? 0.55 : 1,
                        })}
                      >
                        <Icon name="pause" size={13} color={colors.danger} />
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.danger, fontWeight: '700', fontSize: 12.5 },
                          ]}
                        >
                          Stop queue now
                        </Text>
                      </Pressable>
                    </View>
                  ) : null}
                </ScrollView>
              </Pressable>
            </Animated.View>

            {/* Floating Hours Dropdown (overlays without resizing the Work Queue card) */}
            {durationOpen && durationAnchor ? (
              <>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Close duration menu"
                  onPress={closeDurationMenu}
                  style={[StyleSheet.absoluteFill, { zIndex: 15 }]}
                />
                <Animated.View
                  style={[
                    durationPopoverStyle,
                    {
                      position: 'absolute',
                      zIndex: 20,
                      left: Math.max(12, Math.min(durationAnchor.x, winW - 220 - 12)),
                      width: 220,
                      ...(durationOpenUpward
                        ? { bottom: winH - durationAnchor.y + 6 }
                        : { top: durationAnchor.y + durationAnchor.height + 6 }),
                      backgroundColor: colors.surfaceRaised,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      padding: 4,
                      gap: 2,
                      ...(Platform.OS === 'web'
                        ? { boxShadow: colors.shadowCard }
                        : {
                            shadowColor: '#000000',
                            shadowOpacity: 0.36,
                            shadowRadius: 16,
                            shadowOffset: { width: 0, height: 8 },
                            elevation: 14,
                          }),
                    },
                  ]}
                >
                  <Pressable onPress={(e) => e.stopPropagation()} style={{ gap: 2 }}>
                    {SHIFT_HOURS_OPTIONS.map((hours) => {
                      const selected = hours === selectedHours;
                      return (
                        <Pressable
                          key={hours}
                          accessibilityRole="radio"
                          accessibilityState={{ selected }}
                          onPress={() => {
                            if (Platform.OS !== 'web') {
                              void Haptics.selectionAsync().catch(() => {});
                            }
                            setSelectedHours(hours);
                            closeDurationMenu();
                          }}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: spacing.sm,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 8,
                            borderRadius: radius.sm,
                            borderCurve: 'continuous',
                            backgroundColor: selected
                              ? colors.accentSoft
                              : pressed
                                ? colors.surface
                                : 'transparent',
                          })}
                        >
                          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                            <View style={{ width: 14, alignItems: 'center' }}>
                              {selected ? (
                                <Icon name="check" size={12} color={colors.accent} />
                              ) : null}
                            </View>
                            <Text
                              style={[
                                typography.caption,
                                typography.tabular,
                                {
                                  color: selected ? colors.accent : colors.text,
                                  fontWeight: selected ? '700' : '500',
                                  fontSize: 13,
                                },
                              ]}
                            >
                              {formatHoursLabel(hours)}
                            </Text>
                          </View>
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.textMuted, fontSize: 11.5 },
                            ]}
                          >
                            {`until ${formatTargetClock(hours)}`}
                          </Text>
                        </Pressable>
                      );
                    })}
                  </Pressable>
                </Animated.View>
              </>
            ) : null}
          </Pressable>
        </Modal>
      ) : null}
    </View>
  );
}
