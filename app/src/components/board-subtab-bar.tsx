import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Platform, Pressable, ScrollView, Text, View } from 'react-native';
import Animated, {
  Easing,
  ReduceMotion,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withTiming,
} from 'react-native-reanimated';

import { radius, spacing, typography, useAppTheme } from '@/theme';

export interface BoardSubtab {
  key: string;
  label: string;
  count: number;
}

export interface BoardSubtabBarProps {
  segments: BoardSubtab[];
  activeKey: string;
  onSelect: (key: string) => void;
}

const EASE_IN_OUT = Easing.bezier(0.77, 0, 0.175, 1);

/**
 * Connected underline sub-tab bar (Option 1) that sits flush inside the merged
 * Work `colors.surface` header directly under the top segmented control.
 *
 * Uses a single childless UI-thread Reanimated underline (`translateX` + `width`)
 * with zero sibling relayout, selection haptics on press, smooth auto-centering,
 * and `ReduceMotion.System` support.
 */
export function BoardSubtabBar({ segments, activeKey, onSelect }: BoardSubtabBarProps) {
  const { colors } = useAppTheme();
  const reducedMotion = useReducedMotion();

  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const viewportWidthRef = useRef(0);
  const contentWidthRef = useRef(0);
  const hasMeasuredInitialRef = useRef(false);

  const [layouts, setLayouts] = useState<Record<string, { x: number; width: number }>>({});

  const barX = useSharedValue(0);
  const barW = useSharedValue(0);
  const barOpacity = useSharedValue(0);

  const scrollToSegment = useCallback(
    (key: string, animated: boolean) => {
      const l = layouts[key];
      const vw = viewportWidthRef.current;
      const cw = contentWidthRef.current;
      if (!l || vw <= 0 || cw <= vw) return;
      const centerInContent = spacing.lg + l.x + l.width * 0.5;
      const targetX = Math.max(0, Math.min(cw - vw, centerInContent - vw * 0.5));
      scrollRef.current?.scrollTo({ x: targetX, animated: animated && !reducedMotion });
    },
    [layouts, reducedMotion],
  );

  useEffect(() => {
    const target = layouts[activeKey];
    if (!target || target.width <= 0) return;

    if (!hasMeasuredInitialRef.current) {
      hasMeasuredInitialRef.current = true;
      barX.set(target.x);
      barW.set(target.width);
      barOpacity.set(1);
      scrollToSegment(activeKey, false);
      return;
    }

    barX.set(
      withTiming(target.x, {
        duration: 240,
        easing: EASE_IN_OUT,
        reduceMotion: ReduceMotion.System,
      }),
    );
    barW.set(
      withTiming(target.width, {
        duration: 240,
        easing: EASE_IN_OUT,
        reduceMotion: ReduceMotion.System,
      }),
    );
    barOpacity.set(1);
    scrollToSegment(activeKey, true);
  }, [activeKey, barOpacity, barW, barX, layouts, scrollToSegment]);

  const indicatorStyle = useAnimatedStyle(() => ({
    opacity: barOpacity.get(),
    width: barW.get(),
    transform: [{ translateX: barX.get() }],
  }));

  const handlePress = useCallback(
    (key: string) => {
      if (key === activeKey) return;
      if (Platform.OS !== 'web') {
        void Haptics.selectionAsync().catch(() => {});
      }
      onSelect(key);
    },
    [activeKey, onSelect],
  );

  return (
    <ScrollView
      ref={scrollRef}
      horizontal
      showsHorizontalScrollIndicator={false}
      onLayout={(e) => {
        viewportWidthRef.current = e.nativeEvent.layout.width;
      }}
      onContentSizeChange={(w) => {
        contentWidthRef.current = w;
      }}
      contentContainerStyle={{
        paddingHorizontal: spacing.lg,
        paddingTop: 4,
      }}
    >
      <View
        accessibilityRole="tablist"
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          gap: 2,
          position: 'relative',
        }}
      >
        {/* Sliding 2.5px Accent Underline (flush along the header's bottom edge) */}
        <Animated.View
          pointerEvents="none"
          style={[
            {
              position: 'absolute',
              bottom: 0,
              left: 0,
              height: 2.5,
              borderTopLeftRadius: 2,
              borderTopRightRadius: 2,
              backgroundColor: colors.accent,
            },
            indicatorStyle,
          ]}
        />

        {segments.map((seg) => {
          const active = seg.key === activeKey;
          return (
            <Pressable
              key={seg.key}
              accessibilityRole="tab"
              accessibilityState={{ selected: active }}
              onPress={() => handlePress(seg.key)}
              onLayout={(e) => {
                const { x, width } = e.nativeEvent.layout;
                setLayouts((prev) => {
                  const existing = prev[seg.key];
                  if (
                    existing &&
                    Math.abs(existing.x - x) < 0.5 &&
                    Math.abs(existing.width - width) < 0.5
                  ) {
                    return prev;
                  }
                  return { ...prev, [seg.key]: { x, width } };
                });
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'center',
                gap: 6,
                minHeight: 40,
                paddingHorizontal: spacing.sm + 3,
                paddingTop: 6,
                paddingBottom: 9,
                opacity: pressed && !active ? 0.7 : 1,
              })}
            >
              <Text
                numberOfLines={1}
                style={[
                  typography.subhead,
                  {
                    fontSize: 13.5,
                    color: active ? colors.accent : colors.textSecondary,
                    fontWeight: active ? '700' : '500',
                  },
                ]}
              >
                {seg.label}
              </Text>
              <View
                style={{
                  minWidth: 20,
                  height: 18,
                  paddingHorizontal: 6,
                  borderRadius: radius.full,
                  alignItems: 'center',
                  justifyContent: 'center',
                  backgroundColor: active ? colors.accentSoft : colors.neutralSoft,
                }}
              >
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    {
                      fontSize: 11,
                      fontWeight: '700',
                      color: active ? colors.accent : colors.textMuted,
                    },
                  ]}
                >
                  {seg.count}
                </Text>
              </View>
            </Pressable>
          );
        })}
      </View>
    </ScrollView>
  );
}
