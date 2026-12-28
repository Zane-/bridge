import { GlassView, isLiquidGlassAvailable } from 'expo-glass-effect';
import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import Animated, {
  Easing,
  ReduceMotion,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withSpring,
  withTiming,
} from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';

import { radius, spacing, typography, useAppTheme } from '@/theme';

export interface LiquidGlassSegment {
  key: string;
  label: string;
  count?: number;
}

export interface LiquidGlassSegmentBarProps {
  segments: LiquidGlassSegment[];
  activeKey: string;
  onSelect: (key: string) => void;
}

const RAIL_PAD = 3;
const EASE_IN_OUT = Easing.bezier(0.77, 0, 0.175, 1);

function project(velocity: number, decelerationRate = 0.992): number {
  'worklet';
  return ((velocity / 1000) * decelerationRate) / (1 - decelerationRate);
}

function rubberband(overshoot: number, dimension: number, constant = 0.55): number {
  'worklet';
  return (overshoot * dimension * constant) / (dimension + constant * Math.abs(overshoot));
}

function findNearestIndex(center: number, xs: number[], ws: number[]): number {
  'worklet';
  let best = 0;
  let bestDist = Infinity;
  for (let i = 0; i < xs.length; i += 1) {
    const segCenter = xs[i]! + ws[i]! * 0.5;
    const dist = Math.abs(center - segCenter);
    if (dist < bestDist) {
      bestDist = dist;
      best = i;
    }
  }
  return best;
}

function interpolateWidth(center: number, xs: number[], ws: number[]): number {
  'worklet';
  const n = xs.length;
  if (n === 0) return 0;
  if (n === 1) return ws[0]!;
  const firstCenter = xs[0]! + ws[0]! * 0.5;
  if (center <= firstCenter) return ws[0]!;
  const lastCenter = xs[n - 1]! + ws[n - 1]! * 0.5;
  if (center >= lastCenter) return ws[n - 1]!;
  for (let i = 0; i < n - 1; i += 1) {
    const c0 = xs[i]! + ws[i]! * 0.5;
    const c1 = xs[i + 1]! + ws[i + 1]! * 0.5;
    if (center >= c0 && center <= c1) {
      const span = Math.max(1, c1 - c0);
      const t = (center - c0) / span;
      return ws[i]! + (ws[i + 1]! - ws[i]!) * t;
    }
  }
  return ws[n - 1]!;
}

/**
 * Connected liquid-glass segmented rail with a UI-thread sliding glass lens.
 *
 * - Tap any segment to glide the glass lens smoothly into place and auto-center it.
 * - Drag directly on the active glass lens to scrub across connected columns with
 *   fluid width morphing, edge rubber-banding, per-detent selection haptics, and
 *   velocity-preserving spring handoff.
 * - Drag anywhere else on the rail to scroll horizontally when columns overflow.
 */
export function LiquidGlassSegmentBar({
  segments,
  activeKey,
  onSelect,
}: LiquidGlassSegmentBarProps) {
  const { colors, mode } = useAppTheme();
  const reducedMotion = useReducedMotion();
  const useNativeGlass = useMemo(
    () => Platform.OS === 'ios' && isLiquidGlassAvailable(),
    [],
  );

  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const viewportWidthRef = useRef(0);
  const contentWidthRef = useRef(0);
  const hasMeasuredInitialRef = useRef(false);

  const [layouts, setLayouts] = useState<Record<string, { x: number; width: number }>>({});
  const [scrubIndex, setScrubIndex] = useState<number | null>(null);

  const activeIndex = useMemo(() => {
    const idx = segments.findIndex((s) => s.key === activeKey);
    return idx >= 0 ? idx : 0;
  }, [activeKey, segments]);

  const segmentKeys = useMemo(() => segments.map((s) => s.key), [segments]);
  const segmentKeysRef = useRef(segmentKeys);
  segmentKeysRef.current = segmentKeys;
  const onSelectRef = useRef(onSelect);
  onSelectRef.current = onSelect;

  const lensX = useSharedValue(RAIL_PAD);
  const lensW = useSharedValue(0);
  const lensScale = useSharedValue(1);
  const lensOpacity = useSharedValue(0);
  const dragStartCenter = useSharedValue(0);
  const isDragging = useSharedValue(0);
  const hoveredIndexSV = useSharedValue(activeIndex);
  const activeIndexSV = useSharedValue(activeIndex);
  const segXs = useSharedValue<number[]>([]);
  const segWs = useSharedValue<number[]>([]);
  const reducedSV = useSharedValue(Boolean(reducedMotion));

  useEffect(() => {
    reducedSV.set(Boolean(reducedMotion));
  }, [reducedMotion, reducedSV]);

  useEffect(() => {
    activeIndexSV.set(activeIndex);
  }, [activeIndex, activeIndexSV]);

  // Sync measured segment bounds into UI-thread shared arrays.
  useEffect(() => {
    const xs: number[] = [];
    const ws: number[] = [];
    for (const seg of segments) {
      const l = layouts[seg.key];
      if (!l || l.width <= 0) return;
      xs.push(l.x);
      ws.push(l.width);
    }
    segXs.set(xs);
    segWs.set(ws);
  }, [layouts, segWs, segXs, segments]);

  const scrollToSegment = useCallback(
    (key: string, animated: boolean) => {
      const l = layouts[key];
      const vw = viewportWidthRef.current;
      const cw = contentWidthRef.current;
      if (!l || vw <= 0 || cw <= vw) return;
      // Add outer horizontal padding offset (spacing.lg) when centering inside ScrollView.
      const centerInContent = spacing.lg + l.x + l.width * 0.5;
      const targetX = Math.max(0, Math.min(cw - vw, centerInContent - vw * 0.5));
      scrollRef.current?.scrollTo({ x: targetX, animated: animated && !reducedMotion });
    },
    [layouts, reducedMotion],
  );

  // Move the sliding glass lens whenever activeKey or segment measurements settle.
  useEffect(() => {
    const target = layouts[activeKey];
    if (!target || target.width <= 0) return;
    if (isDragging.get() === 1) return;

    if (!hasMeasuredInitialRef.current) {
      hasMeasuredInitialRef.current = true;
      lensX.set(target.x);
      lensW.set(target.width);
      lensOpacity.set(1);
      scrollToSegment(activeKey, false);
      return;
    }

    lensX.set(
      withTiming(target.x, {
        duration: 240,
        easing: EASE_IN_OUT,
        reduceMotion: ReduceMotion.System,
      }),
    );
    lensW.set(
      withTiming(target.width, {
        duration: 240,
        easing: EASE_IN_OUT,
        reduceMotion: ReduceMotion.System,
      }),
    );
    lensOpacity.set(1);
    scrollToSegment(activeKey, true);
  }, [activeKey, isDragging, layouts, lensOpacity, lensW, lensX, scrollToSegment]);

  const triggerSelectionHaptic = useCallback(() => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  }, []);

  const handleHoverChange = useCallback(
    (nextIndex: number) => {
      setScrubIndex(nextIndex);
      triggerSelectionHaptic();
    },
    [triggerSelectionHaptic],
  );

  const handleScrubCommit = useCallback(
    (nextIndex: number) => {
      setScrubIndex(null);
      const key = segmentKeysRef.current[nextIndex];
      if (!key) return;
      onSelectRef.current(key);
      scrollToSegment(key, true);
    },
    [scrollToSegment],
  );

  const handleScrubCancel = useCallback(() => {
    setScrubIndex(null);
  }, []);

  const handleSegmentPress = useCallback(
    (key: string) => {
      if (key === activeKey) return;
      triggerSelectionHaptic();
      onSelect(key);
    },
    [activeKey, onSelect, triggerSelectionHaptic],
  );

  const scrollGesture = useMemo(() => Gesture.Native(), []);

  // Smart edge-aware activeOffsetX:
  // - On the leftmost active segment, swiping right grabs the glass lens while swiping left still scrolls the rail.
  // - On the rightmost active segment, swiping left grabs the glass lens while swiping right still scrolls the rail.
  // - On middle segments, dragging either direction scrubs the glass lens across neighbors.
  const scrubGesture = useMemo(() => {
    const count = segments.length;
    const activeOffset: [number, number] =
      count <= 1
        ? [-9999, 9999]
        : activeIndex === 0
          ? [-9999, 6]
          : activeIndex === count - 1
            ? [-6, 9999]
            : [-6, 6];

    let gesture = Gesture.Pan()
      .activeOffsetX(activeOffset)
      .failOffsetY([-12, 12])
      .blocksExternalGesture(scrollGesture);

    if (count > 1 && activeIndex === 0) {
      gesture = gesture.failOffsetX([-6, 9999]);
    } else if (count > 1 && activeIndex === count - 1) {
      gesture = gesture.failOffsetX([-9999, 6]);
    }

    return gesture
      .onStart(() => {
        const xs = segXs.get();
        const ws = segWs.get();
        if (xs.length === 0) return;
        isDragging.set(1);
        dragStartCenter.set(lensX.get() + lensW.get() * 0.5);
        hoveredIndexSV.set(activeIndexSV.get());
        if (!reducedSV.get()) {
          lensScale.set(
            withSpring(1.05, {
              duration: 180,
              dampingRatio: 0.85,
              reduceMotion: ReduceMotion.System,
            }),
          );
        }
      })
      .onUpdate((e) => {
        const xs = segXs.get();
        const ws = segWs.get();
        if (xs.length === 0) return;

        const minCenter = xs[0]! + ws[0]! * 0.5;
        const maxCenter = xs[xs.length - 1]! + ws[ws.length - 1]! * 0.5;
        const railSpan = Math.max(80, maxCenter - minCenter);

        const rawCenter = dragStartCenter.get() + e.translationX;
        let center = rawCenter;
        if (rawCenter < minCenter) {
          center = minCenter + rubberband(rawCenter - minCenter, railSpan, 0.35);
        } else if (rawCenter > maxCenter) {
          center = maxCenter + rubberband(rawCenter - maxCenter, railSpan, 0.35);
        }

        const nextW = interpolateWidth(center, xs, ws);
        const nextX = center - nextW * 0.5;
        lensW.set(nextW);
        lensX.set(nextX);

        const nearest = findNearestIndex(center, xs, ws);
        if (nearest !== hoveredIndexSV.get()) {
          hoveredIndexSV.set(nearest);
          scheduleOnRN(handleHoverChange, nearest);
        }
      })
      .onEnd((e) => {
        const xs = segXs.get();
        const ws = segWs.get();
        if (xs.length === 0) {
          isDragging.set(0);
          scheduleOnRN(handleScrubCancel);
          return;
        }
        const currentCenter = lensX.get() + lensW.get() * 0.5;
        const rawProjected = project(e.velocityX, 0.992);
        const clampedProjected = Math.max(-130, Math.min(130, rawProjected));
        const targetIdx = findNearestIndex(currentCenter + clampedProjected, xs, ws);
        const targetX = xs[targetIdx]!;
        const targetW = ws[targetIdx]!;

        lensX.set(
          withSpring(targetX, {
            duration: 280,
            dampingRatio: 0.82,
            velocity: e.velocityX,
            overshootClamping: true,
            reduceMotion: ReduceMotion.System,
          }),
        );
        lensW.set(
          withSpring(targetW, {
            duration: 280,
            dampingRatio: 0.86,
            overshootClamping: true,
            reduceMotion: ReduceMotion.System,
          }),
        );
        lensScale.set(
          withSpring(1, {
            duration: 220,
            dampingRatio: 0.9,
            reduceMotion: ReduceMotion.System,
          }),
        );
        isDragging.set(0);
        scheduleOnRN(handleScrubCommit, targetIdx);
      })
      .onFinalize((_e, success) => {
        if (!success && isDragging.get() === 1) {
          const xs = segXs.get();
          const ws = segWs.get();
          const fallbackIdx = Math.min(activeIndexSV.get(), Math.max(0, xs.length - 1));
          if (xs.length > 0) {
            lensX.set(
              withSpring(xs[fallbackIdx]!, {
                duration: 260,
                dampingRatio: 0.9,
                overshootClamping: true,
                reduceMotion: ReduceMotion.System,
              }),
            );
            lensW.set(
              withSpring(ws[fallbackIdx]!, {
                duration: 260,
                dampingRatio: 0.9,
                overshootClamping: true,
                reduceMotion: ReduceMotion.System,
              }),
            );
          }
          lensScale.set(
            withSpring(1, {
              duration: 200,
              dampingRatio: 0.9,
              reduceMotion: ReduceMotion.System,
            }),
          );
          isDragging.set(0);
          scheduleOnRN(handleScrubCancel);
        }
      });
  }, [
    activeIndex,
    activeIndexSV,
    dragStartCenter,
    handleHoverChange,
    handleScrubCancel,
    handleScrubCommit,
    hoveredIndexSV,
    isDragging,
    lensScale,
    lensW,
    lensX,
    reducedSV,
    scrollGesture,
    segWs,
    segXs,
    segments.length,
  ]);

  const lensAnimatedStyle = useAnimatedStyle(() => ({
    opacity: lensOpacity.get(),
    width: lensW.get(),
    transform: [{ translateX: lensX.get() }, { scale: lensScale.get() }],
  }));

  const highlightedIndex = scrubIndex ?? activeIndex;
  const activeLayout = layouts[activeKey];

  const isDark = mode === 'dark';
  const railTint = isDark ? 'rgba(11, 15, 25, 0.56)' : 'rgba(226, 232, 240, 0.65)';
  const lensTint = isDark ? 'rgba(56, 189, 248, 0.22)' : 'rgba(2, 132, 199, 0.14)';
  const specularHighlight = isDark ? 'rgba(255, 255, 255, 0.28)' : 'rgba(255, 255, 255, 0.92)';
  const railTopSheen = isDark ? 'rgba(255, 255, 255, 0.08)' : 'rgba(255, 255, 255, 0.72)';

  const webBlurRail =
    Platform.OS === 'web'
      ? ({ backdropFilter: 'blur(12px) saturate(140%)' } as unknown as object)
      : null;
  const webBlurLens =
    Platform.OS === 'web'
      ? ({ backdropFilter: 'blur(14px) saturate(170%)' } as unknown as object)
      : null;

  return (
    <GestureDetector gesture={scrollGesture}>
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
          paddingVertical: spacing.sm,
        }}
      >
        {/* Single Connected Liquid Glass Capsule Rail */}
        <View
          accessibilityRole="tablist"
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            padding: RAIL_PAD,
            position: 'relative',
          }}
        >
          {/* Clipped Glass Rail Backing */}
          <View
            pointerEvents="none"
            style={[
              StyleSheet.absoluteFill,
              {
                borderRadius: radius.full,
                borderCurve: 'continuous',
                overflow: 'hidden',
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: useNativeGlass ? 'transparent' : colors.canvas,
              },
              webBlurRail,
            ]}
          >
            {useNativeGlass ? (
              <GlassView
                glassEffectStyle="clear"
                tintColor={railTint}
                colorScheme={mode}
                style={StyleSheet.absoluteFill}
              />
            ) : null}
            <View
              style={{
                position: 'absolute',
                top: 0,
                left: 14,
                right: 14,
                height: 1,
                backgroundColor: railTopSheen,
              }}
            />
          </View>

          {/* Sliding Liquid Glass Lens Pill (UI-thread animated, zero sibling relayout) */}
          <Animated.View
            pointerEvents="none"
            style={[
              {
                position: 'absolute',
                top: RAIL_PAD,
                bottom: RAIL_PAD,
                left: 0,
                borderRadius: radius.full,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: useNativeGlass ? 'transparent' : colors.accentSoft,
                shadowColor: isDark ? colors.accent : '#0f172a',
                shadowOpacity: isDark ? 0.24 : 0.12,
                shadowRadius: 8,
                shadowOffset: { width: 0, height: 2 },
              },
              webBlurLens,
              lensAnimatedStyle,
            ]}
          >
            <View
              style={[
                StyleSheet.absoluteFill,
                {
                  borderRadius: radius.full,
                  borderCurve: 'continuous',
                  overflow: 'hidden',
                },
              ]}
            >
              {useNativeGlass ? (
                <GlassView
                  glassEffectStyle="regular"
                  isInteractive
                  tintColor={lensTint}
                  colorScheme={mode}
                  style={StyleSheet.absoluteFill}
                />
              ) : null}
              {/* Subtle top specular glass refraction highlight */}
              <View
                style={{
                  position: 'absolute',
                  top: 0.5,
                  left: 12,
                  right: 12,
                  height: 1,
                  borderRadius: 1,
                  backgroundColor: specularHighlight,
                }}
              />
            </View>
          </Animated.View>

          {/* Connected Segments with subtle inter-segment hairlines */}
          {segments.map((seg, idx) => {
            const isHighlighted = idx === highlightedIndex;
            const isSelected = seg.key === activeKey;
            const showDivider =
              idx > 0 && idx !== highlightedIndex && idx - 1 !== highlightedIndex;

            return (
              <React.Fragment key={seg.key}>
                {idx > 0 ? (
                  <View
                    pointerEvents="none"
                    style={{
                      width: 1,
                      height: 14,
                      backgroundColor: colors.borderSubtle,
                      opacity: showDivider ? 0.85 : 0,
                    }}
                  />
                ) : null}
                <Pressable
                  accessibilityRole="tab"
                  accessibilityState={{ selected: isSelected }}
                  onPress={() => handleSegmentPress(seg.key)}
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
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.full,
                    opacity: pressed && !isHighlighted ? 0.72 : 1,
                  })}
                >
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.subhead,
                      {
                        color: isHighlighted ? colors.accent : colors.textSecondary,
                        fontWeight: isHighlighted ? '700' : '500',
                      },
                    ]}
                  >
                    {seg.label}
                  </Text>
                  {seg.count !== undefined ? (
                    <Text
                      style={[
                        typography.caption,
                        typography.tabular,
                        {
                          color: isHighlighted
                            ? colors.accent
                            : seg.count > 0
                              ? colors.textSecondary
                              : colors.textMuted,
                          fontWeight: isHighlighted ? '700' : '600',
                        },
                      ]}
                    >
                      {seg.count}
                    </Text>
                  ) : null}
                </Pressable>
              </React.Fragment>
            );
          })}

          {/* Direct Finger-Scrub Handle aligned over the Active Glass Lens */}
          {activeLayout && activeLayout.width > 0 ? (
            <GestureDetector gesture={scrubGesture}>
              <View
                collapsable={false}
                style={{
                  position: 'absolute',
                  top: 0,
                  bottom: 0,
                  left: activeLayout.x,
                  width: activeLayout.width,
                  borderRadius: radius.full,
                }}
              />
            </GestureDetector>
          ) : null}
        </View>
      </ScrollView>
    </GestureDetector>
  );
}
