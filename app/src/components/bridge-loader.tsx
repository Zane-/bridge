import React, { useEffect, useMemo } from 'react';
import { Text, View } from 'react-native';
import Animated, {
  cancelAnimation,
  Easing,
  type SharedValue,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withRepeat,
  withTiming,
} from 'react-native-reanimated';

import {
  BRIDGE_LOADER_CYCLE_MS,
  BRIDGE_LOADER_REDUCED_CYCLE_MS,
  buildLoaderCells,
  type BridgeLoaderGrid,
  type BridgeLoaderSize,
  computeLoaderGeometry,
  resolveLoaderGridCount,
  resolveLoaderPixelSize,
} from '@/lib/loader-wave';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export type BridgeLoaderTone =
  | 'accent'
  | 'onAccent'
  | 'success'
  | 'warning'
  | 'danger'
  | 'muted';

export interface BridgeLoaderProps {
  /** Preset ('xs'=14, 'sm'=18, 'md'=28, 'lg'=44) or exact pixel dimension. Defaults to 'md'. */
  size?: BridgeLoaderSize;
  /** Semantic color tone from the active Bridge theme. Overridden if `color` is passed. */
  tone?: BridgeLoaderTone;
  /** Explicit hex/rgba color override (e.g. `colors.onAccent`, `iconColor`, `#fff`). */
  color?: string;
  /** Override matrix grid count (default: 3×3 for <= 20px, 4×4 for > 20px). */
  grid?: BridgeLoaderGrid;
  /** Wrap the mesh in Bridge's subtle elevated frame for hero/full-screen loading states. */
  framed?: boolean;
  /** Optional caption shown beneath the loader (best paired with `framed`). */
  label?: string;
  /** Optional monospace subcaption shown beneath `label`. */
  sublabel?: string;
  accessibilityLabel?: string;
}

const MeshCell = React.memo(function MeshCell({
  phase,
  diagNorm,
  cellSize,
  cellRadius,
  color,
  reducedMotion,
}: {
  phase: SharedValue<number>;
  diagNorm: number;
  cellSize: number;
  cellRadius: number;
  color: string;
  reducedMotion: boolean;
}) {
  const animatedStyle = useAnimatedStyle(() => {
    const p = phase.get();
    if (reducedMotion) {
      return {
        opacity: 0.34 + 0.48 * p * (1 - diagNorm * 0.22),
        transform: [{ scale: 0.92 }],
      };
    }

    const raw = p - diagNorm * 0.56;
    const d = raw - Math.floor(raw);
    let energy = 0;
    if (d < 0.14) {
      const t = d / 0.14;
      energy = t * t * (3 - 2 * t);
    } else if (d < 0.62) {
      const t = (d - 0.14) / 0.48;
      const inv = 1 - t;
      energy = inv * inv;
    }

    return {
      opacity: 0.17 + energy * 0.83,
      transform: [{ scale: 0.68 + energy * 0.36 }],
    };
  }, [diagNorm, reducedMotion]);

  return (
    <Animated.View
      style={[
        {
          width: cellSize,
          height: cellSize,
          borderRadius: cellRadius,
          backgroundColor: color,
        },
        animatedStyle,
      ]}
    />
  );
});

export function BridgeLoader({
  size = 'md',
  tone = 'accent',
  color,
  grid,
  framed = false,
  label,
  sublabel,
  accessibilityLabel,
}: BridgeLoaderProps) {
  const { colors } = useAppTheme();
  const reducedMotion = Boolean(useReducedMotion());
  const pixelSize = resolveLoaderPixelSize(size);
  const gridCount = resolveLoaderGridCount(pixelSize, grid);
  const { gap, cellSize, cellRadius } = useMemo(
    () => computeLoaderGeometry(pixelSize, gridCount),
    [gridCount, pixelSize],
  );

  const resolvedColor = useMemo(() => {
    if (color) return color;
    switch (tone) {
      case 'onAccent':
        return colors.onAccent;
      case 'success':
        return colors.success;
      case 'warning':
        return colors.warning;
      case 'danger':
        return colors.danger;
      case 'muted':
        return colors.textMuted;
      case 'accent':
      default:
        return colors.accent;
    }
  }, [color, colors, tone]);

  const rows = useMemo(() => {
    const cells = buildLoaderCells(gridCount);
    const grouped: (typeof cells)[] = [];
    for (let r = 0; r < gridCount; r += 1) {
      grouped.push(cells.slice(r * gridCount, (r + 1) * gridCount));
    }
    return grouped;
  }, [gridCount]);

  // Single Reanimated UI-thread clock shared by all cells in this loader instance.
  const phase = useSharedValue(0);
  useEffect(() => {
    phase.set(0);
    if (reducedMotion) {
      phase.set(
        withRepeat(
          withTiming(1, {
            duration: BRIDGE_LOADER_REDUCED_CYCLE_MS,
            easing: Easing.inOut(Easing.sin),
          }),
          -1,
          true,
        ),
      );
    } else {
      phase.set(
        withRepeat(
          withTiming(1, {
            duration: BRIDGE_LOADER_CYCLE_MS,
            easing: Easing.linear,
          }),
          -1,
          false,
        ),
      );
    }
    return () => {
      cancelAnimation(phase);
    };
  }, [phase, reducedMotion]);

  const meshNode = (
    <View
      accessibilityRole="progressbar"
      accessibilityLabel={accessibilityLabel ?? label ?? 'Loading'}
      style={{
        width: pixelSize,
        height: pixelSize,
        gap,
        justifyContent: 'center',
        alignItems: 'center',
      }}
    >
      {rows.map((rowCells, rowIdx) => (
        <View key={rowIdx} style={{ flexDirection: 'row', gap }}>
          {rowCells.map((cell) => (
            <MeshCell
              key={cell.key}
              phase={phase}
              diagNorm={cell.diagNorm}
              cellSize={cellSize}
              cellRadius={cellRadius}
              color={resolvedColor}
              reducedMotion={reducedMotion}
            />
          ))}
        </View>
      ))}
    </View>
  );

  if (!framed && !label && !sublabel) {
    return meshNode;
  }

  return (
    <View style={{ alignItems: 'center', justifyContent: 'center', gap: spacing.sm + 2 }}>
      {framed ? (
        <View
          style={{
            padding: pixelSize >= 36 ? spacing.md : spacing.sm + 2,
            borderRadius: pixelSize >= 36 ? radius.lg : radius.md,
            borderCurve: 'continuous',
            backgroundColor: colors.surfaceMuted,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          {meshNode}
        </View>
      ) : (
        meshNode
      )}
      {label || sublabel ? (
        <View style={{ alignItems: 'center', gap: 2 }}>
          {label ? (
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              {label}
            </Text>
          ) : null}
          {sublabel ? (
            <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
              {sublabel}
            </Text>
          ) : null}
        </View>
      ) : null}
    </View>
  );
}
