import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Platform,
  ScrollView,
  type ScrollViewProps,
  StyleSheet,
  type StyleProp,
  View,
  type ViewStyle,
} from 'react-native';
import Animated, {
  Extrapolation,
  interpolate,
  ReduceMotion,
  useAnimatedReaction,
  useAnimatedScrollHandler,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withSpring,
} from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';

import { BridgeLoader } from '@/components/bridge-loader';
import { useTabBarBottomInset } from '@/components/tab-screen-frame';
import { radius, useAppTheme } from '@/theme';

const PULL_THRESHOLD = 68;
const HOLD_HEIGHT = 56;
const MIN_VISIBLE_MS = 450;
const SAFETY_TIMEOUT_MS = 15_000;

export interface BridgeRefreshScrollViewProps extends Omit<ScrollViewProps, 'refreshControl'> {
  /** External loading/refreshing flag from store or screen state. */
  refreshing: boolean;
  /** Pull-to-refresh handler (may return a Promise or void). */
  onRefresh: () => void | Promise<void>;
  /** Optional style for the outer clipped wrapper (defaults to `{ flex: 1 }`). */
  containerStyle?: StyleProp<ViewStyle>;
  /**
   * Opt out of automatic bottom tab-bar clearance from `<TabScreenFrame>`.
   * Leave `false` (default) so scrolled lists never get trapped behind the floating navbar.
   */
  disableTabBarInset?: boolean;
}

function triggerDetentHaptic() {
  void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
}

/**
 * Custom pull-to-refresh ScrollView powered by Bridge's diagonal Matrix Wave `<BridgeLoader>`.
 *
 * - Runs pull progress, diagonal cell scrubbing, threshold detent haptics, and hold snapback
 *   entirely on the UI thread via Reanimated 4 worklets (only `transform` and `opacity`).
 * - Falls back cleanly to a plain `<ScrollView>` on Web (no stock iOS spinner anywhere).
 */
export function BridgeRefreshScrollView({
  refreshing,
  onRefresh,
  containerStyle,
  disableTabBarInset = false,
  contentContainerStyle,
  scrollIndicatorInsets,
  style,
  children,
  bounces = true,
  alwaysBounceVertical = true,
  scrollEventThrottle = 16,
  ...rest
}: BridgeRefreshScrollViewProps) {
  const { colors } = useAppTheme();
  const reducedMotion = Boolean(useReducedMotion());
  const tabBarInset = useTabBarBottomInset();
  const effectiveBottomInset = disableTabBarInset ? 0 : tabBarInset;

  const mergedContentContainerStyle = useMemo<StyleProp<ViewStyle>>(() => {
    if (effectiveBottomInset <= 0) return contentContainerStyle;
    const flat = StyleSheet.flatten(contentContainerStyle) as ViewStyle | undefined;
    const rawBottom = flat?.paddingBottom ?? flat?.paddingVertical ?? flat?.padding;
    const existingBottom = typeof rawBottom === 'number' && Number.isFinite(rawBottom) ? rawBottom : 0;
    const targetBottom = Math.max(existingBottom, effectiveBottomInset + 16);
    return [contentContainerStyle, { paddingBottom: targetBottom }];
  }, [contentContainerStyle, effectiveBottomInset]);

  const mergedScrollIndicatorInsets = useMemo(() => {
    if (effectiveBottomInset <= 0) return scrollIndicatorInsets;
    const existingBottom = scrollIndicatorInsets?.bottom ?? 0;
    return {
      ...scrollIndicatorInsets,
      bottom: Math.max(existingBottom, effectiveBottomInset),
    };
  }, [scrollIndicatorInsets, effectiveBottomInset]);

  const [pullActive, setPullActive] = useState(false);

  const pullDistance = useSharedValue(0);
  const pullProgress = useSharedValue(0);
  const holdOffset = useSharedValue(0);
  const isDragging = useSharedValue(false);
  const isRefreshingSV = useSharedValue(false);
  const armed = useSharedValue(false);

  const mountedRef = useRef(true);
  const refreshingRef = useRef(refreshing);
  refreshingRef.current = refreshing;
  const onRefreshRef = useRef(onRefresh);
  onRefreshRef.current = onRefresh;

  const activeRefreshRef = useRef(false);
  const awaitingExternalRef = useRef(false);
  const sawExternalTrueRef = useRef(false);
  const startedAtRef = useRef(0);
  const finishTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const safetyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clearTimers = useCallback(() => {
    if (finishTimerRef.current) {
      clearTimeout(finishTimerRef.current);
      finishTimerRef.current = null;
    }
    if (safetyTimerRef.current) {
      clearTimeout(safetyTimerRef.current);
      safetyTimerRef.current = null;
    }
  }, []);

  const finishPullRefresh = useCallback(() => {
    if (!activeRefreshRef.current) return;
    activeRefreshRef.current = false;
    awaitingExternalRef.current = false;
    sawExternalTrueRef.current = false;
    clearTimers();
    if (mountedRef.current) {
      setPullActive(false);
    }
    isRefreshingSV.set(false);
    armed.set(false);
    holdOffset.set(
      withSpring(0, {
        duration: 300,
        dampingRatio: 1,
        overshootClamping: true,
        reduceMotion: ReduceMotion.System,
      }),
    );
  }, [armed, clearTimers, holdOffset, isRefreshingSV]);

  const scheduleFinishAfterDwell = useCallback(() => {
    const elapsed = Date.now() - startedAtRef.current;
    const waitMs = Math.max(0, MIN_VISIBLE_MS - elapsed);
    if (waitMs === 0) {
      finishPullRefresh();
      return;
    }
    if (finishTimerRef.current) clearTimeout(finishTimerRef.current);
    finishTimerRef.current = setTimeout(() => {
      finishPullRefresh();
    }, waitMs);
  }, [finishPullRefresh]);

  const startPullRefresh = useCallback(() => {
    if (activeRefreshRef.current) return;
    activeRefreshRef.current = true;
    startedAtRef.current = Date.now();
    sawExternalTrueRef.current = refreshingRef.current;
    setPullActive(true);
    clearTimers();

    safetyTimerRef.current = setTimeout(() => {
      finishPullRefresh();
    }, SAFETY_TIMEOUT_MS);

    let result: void | Promise<void>;
    try {
      result = onRefreshRef.current();
    } catch {
      scheduleFinishAfterDwell();
      return;
    }

    if (result && typeof (result as Promise<void>).then === 'function') {
      awaitingExternalRef.current = false;
      void (result as Promise<void>).then(
        () => scheduleFinishAfterDwell(),
        () => scheduleFinishAfterDwell(),
      );
    } else {
      awaitingExternalRef.current = true;
      // If the caller toggled `refreshing` asynchronously, the effect below catches its completion.
      // If `refreshing` never turns true within the minimum dwell, close cleanly.
      finishTimerRef.current = setTimeout(() => {
        if (!refreshingRef.current) {
          finishPullRefresh();
        }
      }, MIN_VISIBLE_MS);
    }
  }, [clearTimers, finishPullRefresh, scheduleFinishAfterDwell]);

  useEffect(() => {
    if (!activeRefreshRef.current || !awaitingExternalRef.current) return;
    if (refreshing) {
      sawExternalTrueRef.current = true;
      return;
    }
    if (sawExternalTrueRef.current) {
      scheduleFinishAfterDwell();
    }
  }, [refreshing, scheduleFinishAfterDwell]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearTimers();
    };
  }, [clearTimers]);

  useAnimatedReaction(
    () => isDragging.get() && !isRefreshingSV.get() && pullDistance.get() >= PULL_THRESHOLD,
    (isArmed, wasArmed) => {
      if (isArmed !== wasArmed) {
        armed.set(isArmed);
        if (isArmed) {
          scheduleOnRN(triggerDetentHaptic);
        }
      }
    },
  );

  const scrollHandler = useAnimatedScrollHandler({
    onBeginDrag: () => {
      isDragging.set(true);
    },
    onScroll: (event) => {
      const pull = Math.max(0, -event.contentOffset.y);
      pullDistance.set(pull);
      pullProgress.set(Math.min(1, pull / PULL_THRESHOLD));
    },
    onEndDrag: () => {
      isDragging.set(false);
      if (!isRefreshingSV.get() && pullDistance.get() >= PULL_THRESHOLD) {
        isRefreshingSV.set(true);
        holdOffset.set(
          withSpring(HOLD_HEIGHT, {
            duration: 280,
            dampingRatio: 1,
            overshootClamping: true,
            reduceMotion: ReduceMotion.System,
          }),
        );
        scheduleOnRN(startPullRefresh);
      }
    },
  });

  const accentColor = colors.accent;
  const accentBorderColor = colors.accentBorder;

  const indicatorStyle = useAnimatedStyle(() => {
    const revealed = Math.max(pullDistance.get(), holdOffset.get());
    const opacity = interpolate(revealed, [4, 22], [0, 1], Extrapolation.CLAMP);
    const borderColor =
      isRefreshingSV.get() || armed.get() ? accentColor : accentBorderColor;
    if (reducedMotion) {
      return {
        opacity,
        borderColor,
        transform: [{ translateY: 0 }],
      };
    }
    const clampedReveal = Math.min(revealed, HOLD_HEIGHT * 1.45);
    // Keep the pill at native 1:1 scale on whole integer points so iOS Core Animation never
    // bilinearly resamples its 1pt border or 4pt matrix cells while pulling or holding armed.
    const translateY = Math.round(clampedReveal * 0.5 - HOLD_HEIGHT * 0.5);
    return {
      opacity,
      borderColor,
      transform: [{ translateY }],
    };
  }, [accentBorderColor, accentColor, reducedMotion]);

  const scrollShiftStyle = useAnimatedStyle(() => ({
    transform: [{ translateY: holdOffset.get() }],
  }));

  if (Platform.OS === 'web') {
    return (
      <ScrollView
        style={style}
        contentContainerStyle={mergedContentContainerStyle}
        scrollIndicatorInsets={mergedScrollIndicatorInsets}
        {...rest}
      >
        {children}
      </ScrollView>
    );
  }

  return (
    <View style={[{ flex: 1, overflow: 'hidden' }, containerStyle]}>
      <View
        pointerEvents="none"
        style={{
          position: 'absolute',
          top: 0,
          left: 0,
          right: 0,
          height: HOLD_HEIGHT,
          alignItems: 'center',
          justifyContent: 'center',
          zIndex: 2,
        }}
      >
        <Animated.View
          style={[
            {
              padding: 9,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.surfaceMuted,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              alignItems: 'center',
              justifyContent: 'center',
            },
            indicatorStyle,
          ]}
        >
          <BridgeLoader
            size={22}
            grid={4}
            tone="accent"
            pullProgress={pullProgress}
            animating={pullActive}
            accessibilityLabel="Pull to refresh"
          />
        </Animated.View>
      </View>

      <Animated.ScrollView
        {...rest}
        contentContainerStyle={mergedContentContainerStyle}
        scrollIndicatorInsets={mergedScrollIndicatorInsets}
        style={[{ flex: 1 }, style, scrollShiftStyle]}
        bounces={bounces}
        alwaysBounceVertical={alwaysBounceVertical}
        scrollEventThrottle={scrollEventThrottle}
        onScroll={scrollHandler}
      >
        {children}
      </Animated.ScrollView>
    </View>
  );
}
