import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Platform,
  ScrollView,
  type ScrollViewProps,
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
import { radius, spacing, useAppTheme } from '@/theme';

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
  style,
  children,
  bounces = true,
  alwaysBounceVertical = true,
  scrollEventThrottle = 16,
  ...rest
}: BridgeRefreshScrollViewProps) {
  const { colors } = useAppTheme();
  const reducedMotion = Boolean(useReducedMotion());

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

  const indicatorStyle = useAnimatedStyle(() => {
    const revealed = Math.max(pullDistance.get(), holdOffset.get());
    const opacity = interpolate(revealed, [6, 40], [0, 1], Extrapolation.CLAMP);
    if (reducedMotion) {
      return {
        opacity,
        transform: [{ translateY: 0 }, { scale: 1 }],
      };
    }
    const clampedReveal = Math.min(revealed, HOLD_HEIGHT * 1.45);
    const translateY = clampedReveal * 0.5 - HOLD_HEIGHT * 0.5;
    const baseScale = interpolate(revealed, [0, PULL_THRESHOLD], [0.78, 1], Extrapolation.CLAMP);
    const scale = isRefreshingSV.get() ? 1 : armed.get() ? 1.06 : baseScale;
    return {
      opacity,
      transform: [{ translateY }, { scale }],
    };
  }, [reducedMotion]);

  const scrollShiftStyle = useAnimatedStyle(() => ({
    transform: [{ translateY: holdOffset.get() }],
  }));

  if (Platform.OS === 'web') {
    return (
      <ScrollView style={style} {...rest}>
        {children}
      </ScrollView>
    );
  }

  return (
    <View style={[{ flex: 1, overflow: 'hidden' }, containerStyle]}>
      <Animated.View
        pointerEvents="none"
        style={[
          {
            position: 'absolute',
            top: 0,
            left: 0,
            right: 0,
            height: HOLD_HEIGHT,
            alignItems: 'center',
            justifyContent: 'center',
            zIndex: 2,
          },
          indicatorStyle,
        ]}
      >
        <View
          style={{
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: spacing.xs + 3,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            backgroundColor: colors.surfaceMuted,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          <BridgeLoader
            size={22}
            grid={4}
            tone="accent"
            pullProgress={pullProgress}
            animating={pullActive}
            accessibilityLabel="Pull to refresh"
          />
        </View>
      </Animated.View>

      <Animated.ScrollView
        {...rest}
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
