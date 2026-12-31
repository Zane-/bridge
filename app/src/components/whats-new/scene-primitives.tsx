import React, { useEffect } from 'react';
import { Text, View } from 'react-native';
import Animated, {
  Easing,
  ReduceMotion,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withDelay,
  withSpring,
  withTiming,
} from 'react-native-reanimated';

import { radius, spacing, typography, useAppTheme } from '@/theme';

import { Icon, type IconName } from '../icon';

export const EASE_OUT = Easing.bezier(0.23, 1, 0.32, 1);

export function useStaggerEntrance(active: boolean, delayMs: number, offsetY = 10) {
  const reduced = useReducedMotion();
  const progress = useSharedValue(0);

  useEffect(() => {
    if (!active) {
      progress.set(0);
      return;
    }
    if (reduced) {
      progress.set(withTiming(1, { duration: 160, easing: EASE_OUT }));
      return;
    }
    progress.set(0);
    progress.set(
      withDelay(
        delayMs,
        withSpring(1, { duration: 380, dampingRatio: 0.86, reduceMotion: ReduceMotion.System }),
      ),
    );
  }, [active, delayMs, progress, reduced]);

  return useAnimatedStyle(() => {
    const p = progress.get();
    return {
      opacity: p,
      transform: reduced
        ? []
        : [{ translateY: (1 - p) * offsetY }, { scale: 0.96 + 0.04 * p }],
    };
  });
}

type SceneTone = 'accent' | 'success' | 'warning' | 'danger';

function useSceneTone(tone: SceneTone) {
  const { colors } = useAppTheme();
  switch (tone) {
    case 'success':
      return { fg: colors.success, soft: colors.successSoft, border: colors.successBorder };
    case 'warning':
      return { fg: colors.warning, soft: colors.warningSoft, border: colors.warningBorder };
    case 'danger':
      return { fg: colors.danger, soft: colors.dangerSoft, border: colors.dangerBorder };
    case 'accent':
    default:
      return { fg: colors.accent, soft: colors.accentSoft, border: colors.accentBorder };
  }
}

/** A card with an icon, two lines of text and an optional status pill. */
export function SceneRow({
  active,
  index,
  icon,
  tone,
  title,
  detail,
  pill,
}: {
  active: boolean;
  index: number;
  icon: IconName;
  tone: SceneTone;
  title: string;
  detail: string;
  pill?: string;
}) {
  const { colors } = useAppTheme();
  const { fg, soft, border } = useSceneTone(tone);
  const entrance = useStaggerEntrance(active, 60 + index * 90, 10);

  return (
    <Animated.View
      style={[
        {
          flexDirection: 'row',
          alignItems: 'center',
          gap: spacing.sm,
          paddingHorizontal: spacing.md,
          paddingVertical: 9,
          borderRadius: radius.md,
          backgroundColor: colors.surface,
          borderWidth: 1,
          borderColor: colors.border,
        },
        entrance,
      ]}
    >
      <View
        style={{
          width: 28,
          height: 28,
          borderRadius: 10,
          backgroundColor: soft,
          alignItems: 'center',
          justifyContent: 'center',
          flexShrink: 0,
        }}
      >
        <Icon name={icon} size={14} color={fg} />
      </View>
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
          {title}
        </Text>
        <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}>
          {detail}
        </Text>
      </View>
      {pill ? (
        <View
          style={{
            paddingHorizontal: 8,
            paddingVertical: 3,
            borderRadius: radius.full,
            backgroundColor: soft,
            borderWidth: 1,
            borderColor: border,
            flexShrink: 0,
          }}
        >
          <Text style={[typography.caption, { color: fg, fontSize: 10.5, fontWeight: '700' }]}>
            {pill}
          </Text>
        </View>
      ) : null}
    </Animated.View>
  );
}

type SceneRowData = Omit<React.ComponentProps<typeof SceneRow>, 'active' | 'index'>;

export function SceneRows({ active, rows }: { active: boolean; rows: SceneRowData[] }) {
  return (
    <View style={{ width: '100%', maxWidth: 340, gap: 8 }}>
      {rows.map((row, index) => (
        <SceneRow key={row.title} active={active} index={index} {...row} />
      ))}
    </View>
  );
}
