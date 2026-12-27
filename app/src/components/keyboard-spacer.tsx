import React, { useLayoutEffect } from 'react';
import { Platform, View } from 'react-native';
import { useKeyboardContext, useKeyboardHandler } from 'react-native-keyboard-controller';
import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated';

export interface KeyboardSpacerProps {
  /**
   * Resting bottom clearance (pt) when the keyboard is closed (e.g. home-indicator
   * safe area or floating NativeTabs clearance). When the keyboard rises past this
   * clearance, the spacer smoothly tracks the exact keyboard height at 120fps on
   * the UI thread — including frame-by-frame interactive swipe-to-dismiss.
   */
  closedHeight: number;
  /** Extra spacing above the keyboard when open (default 0 = flush on keyboard edge). */
  openedOffset?: number;
  /** Background color matching the docked composer above it so there is no color seam. */
  backgroundColor?: string;
}

function NativeKeyboardSpacer({
  closedHeight,
  openedOffset = 0,
  backgroundColor,
}: KeyboardSpacerProps) {
  const { reanimated } = useKeyboardContext();
  const kbHeight = useSharedValue(0);

  // Sync if the keyboard is already open when this screen mounts.
  useLayoutEffect(() => {
    const current = Math.max(0, -reanimated.height.get());
    kbHeight.set(current);
  }, [kbHeight, reanimated.height]);

  useKeyboardHandler(
    {
      onMove: (e) => {
        'worklet';
        kbHeight.set(Math.max(0, e.height));
      },
      onInteractive: (e) => {
        'worklet';
        kbHeight.set(Math.max(0, e.height));
      },
      onEnd: (e) => {
        'worklet';
        kbHeight.set(Math.max(0, e.height));
      },
    },
    [],
  );

  const animatedStyle = useAnimatedStyle(() => {
    'worklet';
    const h = kbHeight.get();
    return {
      height: h > 0 ? Math.max(closedHeight, h + openedOffset) : closedHeight,
    };
  }, [closedHeight, openedOffset]);

  return (
    <Animated.View
      pointerEvents="none"
      style={[{ width: '100%', backgroundColor }, animatedStyle]}
    />
  );
}

export function KeyboardSpacer(props: KeyboardSpacerProps) {
  if (Platform.OS === 'web') {
    if (props.closedHeight <= 0) return null;
    return (
      <View
        pointerEvents="none"
        style={{
          width: '100%',
          height: props.closedHeight,
          backgroundColor: props.backgroundColor,
        }}
      />
    );
  }
  return <NativeKeyboardSpacer {...props} />;
}
