import React, { useEffect, useMemo } from 'react';
import { Text, View } from 'react-native';
import Animated, {
  Easing,
  ReduceMotion,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withDelay,
  withRepeat,
  withSequence,
  withTiming,
} from 'react-native-reanimated';

import { Avatar } from '@/components/avatar';
import { useChannelTyping } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, TypingIndicator } from '@/types/bridge';

const DOT_EASE = Easing.inOut(Easing.ease);

const PulsingDot = React.memo(function PulsingDot({
  color,
  delay,
}: {
  color: string;
  delay: number;
}) {
  const reducedMotion = useReducedMotion();
  const level = useSharedValue(0);

  useEffect(() => {
    if (reducedMotion) {
      level.set(0.5);
      return;
    }
    level.set(
      withDelay(
        delay,
        withRepeat(
          withSequence(
            withTiming(1, { duration: 320, easing: DOT_EASE, reduceMotion: ReduceMotion.System }),
            withTiming(0, { duration: 360, easing: DOT_EASE, reduceMotion: ReduceMotion.System }),
            withDelay(360, withTiming(0, { duration: 1 })),
          ),
          -1,
          false,
        ),
      ),
    );
  }, [delay, level, reducedMotion]);

  const animStyle = useAnimatedStyle(() => {
    const v = level.get();
    return {
      opacity: 0.32 + 0.68 * v,
      transform: [{ translateY: reducedMotion ? 0 : -2.5 * v }],
    };
  });

  return (
    <Animated.View
      style={[
        {
          width: 4.5,
          height: 4.5,
          borderRadius: 2.25,
          backgroundColor: color,
        },
        animStyle,
      ]}
    />
  );
});

const PulsingDots = React.memo(function PulsingDots({ color }: { color: string }) {
  return (
    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 3, height: 14 }}>
      <PulsingDot color={color} delay={0} />
      <PulsingDot color={color} delay={140} />
      <PulsingDot color={color} delay={280} />
    </View>
  );
});

function normalizeTypingStatus(raw?: string | null): string | null {
  const trimmed = raw?.trim();
  if (!trimmed || trimmed.toLowerCase() === 'typing') return null;
  return trimmed.replace(/\.+$/, '').replace(/…$/, '');
}

function formatTypingLabel(
  typers: TypingIndicator[],
  agentsById: Map<string, AgentPresence>,
): string {
  const resolveName = (agentId: string) =>
    agentsById.get(agentId.toLowerCase())?.display_name || agentId;

  if (typers.length === 1) {
    const first = typers[0];
    const name = resolveName(first.agent_id);
    const cleaned = normalizeTypingStatus(first.status);
    if (cleaned) {
      return `${name} is ${cleaned}…`;
    }
    return `${name} is typing…`;
  }

  const statuses = typers.map((t) => normalizeTypingStatus(t.status));
  const firstStatus = statuses[0];
  const allSameCustom = Boolean(firstStatus) && statuses.every((s) => s === firstStatus);
  const allWorking = statuses.every((s) => Boolean(s));
  const sharedVerb = allSameCustom ? firstStatus : allWorking ? 'working' : 'typing';

  if (typers.length === 2) {
    const n1 = resolveName(typers[0].agent_id);
    const n2 = resolveName(typers[1].agent_id);
    return `${n1} and ${n2} are ${sharedVerb}…`;
  }

  const n1 = resolveName(typers[0].agent_id);
  const n2 = resolveName(typers[1].agent_id);
  const extra = typers.length - 2;
  return `${n1}, ${n2}, and ${extra} ${extra === 1 ? 'other' : 'others'} are ${sharedVerb}…`;
}

export interface TypingIndicatorBarProps {
  channel: string;
  projectSlug?: string;
  agentsById: Map<string, AgentPresence>;
  /**
   * When true, renders as an absolute-positioned floating pill over the bottom of the
   * surrounding list container so typing start/stop causes 0px layout shift in threads & chat.
   */
  floating?: boolean;
}

/**
 * Isolated live typing bar subscribed only to `BridgeTypingContext` so typing events
 * never re-render the parent screen or message list. Fixed single-row height prevents
 * layout jitter in threads while agents stream status updates.
 */
export const TypingIndicatorBar = React.memo(function TypingIndicatorBar({
  channel,
  projectSlug,
  agentsById,
  floating = false,
}: TypingIndicatorBarProps) {
  const { colors } = useAppTheme();
  const typers = useChannelTyping(channel, projectSlug);

  const label = useMemo(
    () => (typers.length > 0 ? formatTypingLabel(typers, agentsById) : ''),
    [agentsById, typers],
  );

  if (typers.length === 0) return null;

  const visibleAvatars = typers.slice(0, 3);
  const avatarRingColor = floating ? colors.surfaceRaised : colors.surfaceMuted;

  const inner = (
    <View
      accessibilityRole="text"
      accessibilityLiveRegion="polite"
      style={
        floating
          ? {
              alignSelf: 'flex-start',
              maxWidth: '100%',
              height: 30,
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs + 2,
              paddingHorizontal: spacing.sm + 2,
              borderRadius: radius.full,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              boxShadow: colors.shadowCard,
            }
          : {
              height: 32,
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs + 2,
              paddingHorizontal: spacing.md,
              backgroundColor: colors.surfaceMuted,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }
      }
    >
      <View style={{ flexDirection: 'row', alignItems: 'center' }}>
        {visibleAvatars.map((ind, idx) => {
          const agent = agentsById.get(ind.agent_id.toLowerCase());
          const displayName = agent?.display_name || ind.agent_id;
          return (
            <View
              key={ind.agent_id}
              style={{
                marginLeft: idx === 0 ? 0 : -5,
                borderRadius: 11,
                borderWidth: 1.5,
                borderColor: avatarRingColor,
                backgroundColor: avatarRingColor,
                zIndex: visibleAvatars.length - idx,
              }}
            >
              <Avatar
                name={displayName}
                agentId={ind.agent_id}
                avatarUrl={agent?.avatar_url}
                size={18}
              />
            </View>
          );
        })}
      </View>

      <PulsingDots color={colors.accent} />

      <Text
        numberOfLines={1}
        style={[
          typography.caption,
          {
            color: colors.textSecondary,
            fontWeight: '600',
            flexShrink: 1,
            minWidth: 0,
          },
          !floating ? { flex: 1 } : null,
        ]}
      >
        {label}
      </Text>
    </View>
  );

  if (floating) {
    return (
      <View
        pointerEvents="none"
        style={{
          position: 'absolute',
          left: spacing.md,
          right: 68,
          bottom: spacing.xs + 4,
          zIndex: 15,
        }}
      >
        {inner}
      </View>
    );
  }

  return inner;
});

/**
 * Tiny isolated live dot for channel pills and forum thread cards when someone is actively typing.
 */
export const ChannelTypingDot = React.memo(function ChannelTypingDot({
  channel,
  projectSlug,
}: {
  channel: string;
  projectSlug?: string;
}) {
  const { colors } = useAppTheme();
  const typers = useChannelTyping(channel, projectSlug);
  const reducedMotion = useReducedMotion();
  const pulse = useSharedValue(0.45);

  useEffect(() => {
    if (typers.length === 0) return;
    if (reducedMotion) {
      pulse.set(0.85);
      return;
    }
    pulse.set(
      withRepeat(
        withSequence(
          withTiming(1, { duration: 500, easing: DOT_EASE, reduceMotion: ReduceMotion.System }),
          withTiming(0.35, { duration: 500, easing: DOT_EASE, reduceMotion: ReduceMotion.System }),
        ),
        -1,
        false,
      ),
    );
  }, [pulse, reducedMotion, typers.length]);

  const animStyle = useAnimatedStyle(() => ({
    opacity: pulse.get(),
  }));

  if (typers.length === 0) return null;

  return (
    <Animated.View
      accessibilityLabel="Typing activity"
      style={[
        {
          width: 7,
          height: 7,
          borderRadius: 3.5,
          backgroundColor: colors.accent,
        },
        animStyle,
      ]}
    />
  );
});
