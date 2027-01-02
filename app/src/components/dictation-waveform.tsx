import React, { useEffect, useMemo } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';
import Animated, {
  cancelAnimation,
  Easing,
  ReduceMotion,
  type SharedValue,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withRepeat,
  withSpring,
  withTiming,
} from 'react-native-reanimated';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import type { DictationStatus } from '@/lib/dictation';
import { radius, typography, useAppTheme } from '@/theme';

export interface DictationWaveformProps {
  /** Real-time normalized vocal level in [0, 1], driven on the UI thread. */
  level: SharedValue<number>;
  /** Whether the waveform animation is active. */
  active: boolean;
  /** Number of symmetric bars (default 7). */
  barCount?: number;
  /** Maximum bar height in points (default 18). */
  maxHeight?: number;
  /** Bar width in points (default 3). */
  barWidth?: number;
  /** Spacing between bars in points (default 3). */
  gap?: number;
  /** Override color (defaults to `colors.accent`). */
  color?: string;
}

const SymmetricBar = React.memo(function SymmetricBar({
  phase,
  level,
  active,
  normPos,
  barWidth,
  maxHeight,
  color,
  reducedMotion,
}: {
  phase: SharedValue<number>;
  level: SharedValue<number>;
  active: boolean;
  normPos: number;
  barWidth: number;
  maxHeight: number;
  color: string;
  reducedMotion: boolean;
}) {
  const absDist = Math.abs(normPos);
  const gaussian = Math.exp(-normPos * normPos * 1.45);

  const animatedStyle = useAnimatedStyle(() => {
    if (!active) {
      return {
        opacity: 0.35,
        transform: [{ scaleY: 0.2 }],
      };
    }

    const energy = Math.max(0.22, Math.min(1, level.get()));
    const p = phase.get();

    if (reducedMotion) {
      const gentle = 0.22 + (0.28 + 0.5 * energy) * gaussian;
      return {
        opacity: 0.55 + 0.45 * gentle,
        transform: [{ scaleY: Math.max(0.22, Math.min(1, gentle)) }],
      };
    }

    const theta = p * Math.PI * 2;
    const ripple =
      0.68 +
      0.22 * Math.sin(theta * 2 - absDist * 2.4) +
      0.10 * Math.cos(theta * 3 + absDist * 1.7);
    const minSilhouette = 0.20 + 0.22 * gaussian;
    const dynamic = energy * ripple * (0.42 + 0.78 * gaussian);
    const scaleY = Math.max(minSilhouette, Math.min(1, dynamic));

    return {
      opacity: 0.52 + 0.48 * scaleY,
      transform: [{ scaleY }],
    };
  }, [absDist, active, gaussian, reducedMotion]);

  return (
    <Animated.View
      style={[
        {
          width: barWidth,
          height: maxHeight,
          borderRadius: barWidth / 2,
          backgroundColor: color,
        },
        animatedStyle,
      ]}
    />
  );
});

/**
 * UI-thread Reanimated Symmetric Bars audio waveform (center-weighted Gaussian envelope
 * reacting smoothly to live vocal amplitude).
 */
export function DictationWaveform({
  level,
  active,
  barCount = 7,
  maxHeight = 18,
  barWidth = 3,
  gap = 3,
  color,
}: DictationWaveformProps) {
  const { colors } = useAppTheme();
  const reducedMotion = Boolean(useReducedMotion());
  const resolvedColor = color ?? colors.accent;

  const bars = useMemo(() => {
    const count = Math.max(3, Math.min(13, Math.round(barCount)));
    const half = (count - 1) / 2;
    return Array.from({ length: count }, (_, idx) => ({
      key: `bar-${idx}`,
      normPos: half > 0 ? (idx - half) / half : 0,
    }));
  }, [barCount]);

  const phase = useSharedValue(0);

  useEffect(() => {
    if (!active) {
      cancelAnimation(phase);
      phase.set(0);
      return;
    }
    phase.set(0);
    phase.set(
      withRepeat(
        withTiming(1, {
          duration: reducedMotion ? 1800 : 1250,
          easing: Easing.linear,
        }),
        -1,
        false,
      ),
    );
    return () => {
      cancelAnimation(phase);
    };
  }, [active, phase, reducedMotion]);

  return (
    <View
      testID="dictation-waveform"
      accessibilityElementsHidden
      importantForAccessibility="no-hide-descendants"
      style={{
        height: maxHeight,
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'center',
        gap,
      }}
    >
      {bars.map((bar) => (
        <SymmetricBar
          key={bar.key}
          phase={phase}
          level={level}
          active={active}
          normPos={bar.normPos}
          barWidth={barWidth}
          maxHeight={maxHeight}
          color={resolvedColor}
          reducedMotion={reducedMotion}
        />
      ))}
    </View>
  );
}

export interface DictationCapsuleControlProps {
  status: DictationStatus;
  level: SharedValue<number>;
  disabled?: boolean;
  refining?: boolean;
  onToggle: () => void;
  onCancel: () => void;
}

const IDLE_CAPSULE_WIDTH = 36;
const ACTIVE_CAPSULE_WIDTH = 92;

/**
 * Option 2 ("Right Capsule") live dictation control for the composer's bottom row:
 * - Idle: compact 36×36 mic button sitting beside Send (with a subtle accent tint while refining).
 * - Active: springs open into a glowing cyan Symmetric Bars capsule with a stop dot,
 *   paired with a compact Discard (×) button on its left.
 */
export function DictationCapsuleControl({
  status,
  level,
  disabled = false,
  refining = false,
  onToggle,
  onCancel,
}: DictationCapsuleControlProps) {
  const { colors, mode } = useAppTheme();
  const reducedMotion = Boolean(useReducedMotion());
  const isActive = status !== 'idle';

  const capsuleWidth = useSharedValue(isActive ? ACTIVE_CAPSULE_WIDTH : IDLE_CAPSULE_WIDTH);

  useEffect(() => {
    const target = isActive ? ACTIVE_CAPSULE_WIDTH : IDLE_CAPSULE_WIDTH;
    if (reducedMotion) {
      capsuleWidth.set(withTiming(target, { duration: 140, easing: Easing.out(Easing.quad) }));
    } else {
      capsuleWidth.set(
        withSpring(target, {
          duration: 320,
          dampingRatio: 0.78,
          reduceMotion: ReduceMotion.System,
        }),
      );
    }
  }, [capsuleWidth, isActive, reducedMotion]);

  const capsuleWidthStyle = useAnimatedStyle(() => ({
    width: capsuleWidth.get(),
  }));

  const activeGlowShadow =
    Platform.OS === 'web'
      ? {
          boxShadow:
            mode === 'dark'
              ? '0 0 14px -3px rgba(56, 189, 248, 0.34)'
              : '0 0 12px -3px rgba(2, 132, 199, 0.22)',
        }
      : undefined;

  return (
    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 0 }}>
      {isActive ? (
        <Pressable
          testID="dictation-cancel-button"
          accessibilityRole="button"
          accessibilityLabel="Discard dictation"
          hitSlop={6}
          onPress={onCancel}
          style={({ pressed }) => ({
            width: 32,
            height: 32,
            borderRadius: radius.full,
            backgroundColor: colors.neutralSoft,
            borderWidth: 1,
            borderColor: colors.neutralBorder,
            alignItems: 'center',
            justifyContent: 'center',
            opacity: pressed ? 0.72 : 1,
          })}
        >
          <Icon name="close" size={13} color={colors.textMuted} />
        </Pressable>
      ) : null}

      <Animated.View
        style={[
          {
            height: 36,
            borderRadius: radius.full,
            overflow: 'hidden',
          },
          capsuleWidthStyle,
        ]}
      >
        <Pressable
          testID="dictation-toggle-button"
          accessibilityRole="button"
          accessibilityLabel={
            status === 'connecting'
              ? 'Connecting live dictation'
              : status === 'finalizing'
                ? 'Finalizing dictation'
                : isActive
                  ? 'Stop live dictation'
                  : 'Start live dictation'
          }
          accessibilityState={{ busy: status === 'connecting' || status === 'finalizing', selected: isActive }}
          disabled={disabled}
          hitSlop={4}
          onPress={onToggle}
          style={({ pressed }) => ({
            width: '100%',
            height: '100%',
            borderRadius: radius.full,
            borderWidth: 1,
            borderColor: isActive || refining ? colors.accentBorder : 'transparent',
            backgroundColor:
              isActive || refining
                ? colors.accentSoft
                : pressed
                  ? colors.neutralSoft
                  : 'transparent',
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 8,
            paddingHorizontal: isActive ? 10 : 0,
            opacity: disabled ? 0.35 : pressed ? 0.78 : 1,
            ...(isActive ? activeGlowShadow : undefined),
          })}
        >
          {isActive ? (
            <>
              <DictationWaveform
                level={level}
                active={status === 'listening' || status === 'connecting'}
                barCount={7}
                maxHeight={18}
                barWidth={3}
                gap={2.5}
                color={colors.accent}
              />
              <View
                style={{
                  width: 16,
                  height: 16,
                  borderRadius: 8,
                  backgroundColor: colors.accent,
                  alignItems: 'center',
                  justifyContent: 'center',
                  flexShrink: 0,
                }}
              >
                <View
                  style={{
                    width: 6,
                    height: 6,
                    borderRadius: 1.5,
                    backgroundColor: colors.onAccent,
                  }}
                />
              </View>
            </>
          ) : (
            <Icon name="mic" size={18} color={refining ? colors.accent : colors.textSecondary} />
          )}
        </Pressable>
      </Animated.View>
    </View>
  );
}

export type DictationPolishVisualState = 'idle' | 'refining' | 'polished';

export interface DictationPolishStatusProps {
  state: DictationPolishVisualState;
  onUndo: () => void;
}

/**
 * Compact, non-blocking inline pill displayed inside the composer card while Layer-2 dictation
 * polish is in flight ("Refining…") or immediately after it applies a change ("Polished · Undo").
 */
export function DictationPolishStatus({ state, onUndo }: DictationPolishStatusProps) {
  const { colors } = useAppTheme();

  if (state === 'idle') return null;

  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        paddingHorizontal: 14,
        paddingTop: 2,
        paddingBottom: 2,
      }}
    >
      {state === 'refining' ? (
        <View
          testID="dictation-polish-refining"
          accessibilityLiveRegion="polite"
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            paddingHorizontal: 10,
            paddingVertical: 4,
            minHeight: 26,
            borderRadius: radius.full,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            maxWidth: '100%',
            flexShrink: 1,
          }}
        >
          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Refining dictation" />
          <Text
            numberOfLines={1}
            style={[
              typography.caption,
              { color: colors.accent, fontWeight: '600', fontSize: 12, flexShrink: 1 },
            ]}
          >
            Refining…
          </Text>
        </View>
      ) : (
        <Pressable
          testID="dictation-polish-undo-button"
          accessibilityRole="button"
          accessibilityLabel="Undo dictation polish"
          hitSlop={6}
          onPress={onUndo}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 5,
            paddingHorizontal: 10,
            paddingVertical: 4,
            minHeight: 28,
            borderRadius: radius.full,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            maxWidth: '100%',
            flexShrink: 1,
            opacity: pressed ? 0.72 : 1,
          })}
        >
          <Icon name="sparkles" size={12} color={colors.accent} />
          <Text
            numberOfLines={1}
            style={[
              typography.caption,
              { color: colors.textSecondary, fontWeight: '600', fontSize: 12, flexShrink: 1 },
            ]}
          >
            Polished
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted, fontSize: 12 }]}>·</Text>
          <Text
            numberOfLines={1}
            style={[
              typography.caption,
              { color: colors.accent, fontWeight: '700', fontSize: 12 },
            ]}
          >
            Undo
          </Text>
        </Pressable>
      )}
    </View>
  );
}
