import React, { useEffect, useMemo, useState } from 'react';
import { Pressable, type StyleProp, Text, View, type ViewStyle } from 'react-native';

import {
  buildTrendSeries,
  formatMetricValue,
  shortSha,
  useLogScaleByDefault,
} from '@/lib/goals';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Goal, GoalEvidence } from '@/types/bridge';

const PLOT_HEIGHT = 148;

function DashedLine({
  color,
  count,
  dashWidth = 6,
  gap = 4,
  thickness = 1.5,
  style,
}: {
  color: string;
  count: number;
  dashWidth?: number;
  gap?: number;
  thickness?: number;
  style?: StyleProp<ViewStyle>;
}) {
  return (
    <View
      pointerEvents="none"
      style={[
        {
          flexDirection: 'row',
          alignItems: 'center',
          overflow: 'hidden',
          gap,
        },
        style,
      ]}
    >
      {Array.from({ length: count }).map((_, idx) => (
        <View
          key={idx}
          style={{
            width: dashWidth,
            height: thickness,
            borderRadius: thickness / 2,
            backgroundColor: color,
            flexShrink: 0,
          }}
        />
      ))}
    </View>
  );
}

export function GoalsTrendChart({
  goal,
  evidence,
}: {
  goal: Goal;
  evidence: GoalEvidence[];
}) {
  const { colors } = useAppTheme();
  const defaultScale = useLogScaleByDefault(goal) ? 'log' : 'linear';
  const [scale, setScale] = useState<'log' | 'linear'>(defaultScale);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [plotWidth, setPlotWidth] = useState(320);

  useEffect(() => {
    setScale(defaultScale);
    setSelectedId(null);
  }, [goal.id, defaultScale]);

  const series = useMemo(
    () => buildTrendSeries(evidence, goal.baseline_value, goal.target_value, scale),
    [evidence, goal.baseline_value, goal.target_value, scale],
  );

  const selectedPoint = useMemo(
    () =>
      series?.points.find((p) => p.id === selectedId) ??
      series?.points[series.points.length - 1] ??
      null,
    [series, selectedId],
  );

  if (!series) {
    return (
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.md,
          backgroundColor: colors.surfaceMuted,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          gap: 4,
        }}
      >
        <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
          No numeric checkpoints yet
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Once a passing hub verification run or agent hypothesis is recorded, it plots here against
          the target line.
        </Text>
      </View>
    );
  }

  return (
    <View style={{ gap: spacing.sm, width: '100%', minWidth: 0 }}>
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.xs,
        }}
      >
        <View
          accessibilityRole="tablist"
          style={{
            flexDirection: 'row',
            borderRadius: radius.md,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            backgroundColor: colors.canvas,
            padding: 3,
            gap: 3,
          }}
        >
          {(['log', 'linear'] as const).map((mode) => {
            const active = scale === mode;
            const disabled = mode === 'log' && series.minValue <= 0;
            return (
              <Pressable
                key={mode}
                accessibilityRole="tab"
                accessibilityState={{ selected: active, disabled }}
                disabled={disabled}
                onPress={() => setScale(mode)}
                style={({ pressed }) => ({
                  paddingHorizontal: 10,
                  paddingVertical: 4,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  backgroundColor: active ? colors.accentSoft : 'transparent',
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : 'transparent',
                  opacity: disabled ? 0.4 : pressed ? 0.78 : 1,
                })}
              >
                <Text
                  style={[
                    typography.caption,
                    {
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '700' : '500',
                    },
                  ]}
                >
                  {mode === 'log' ? 'Log' : 'Linear'}
                </Text>
              </Pressable>
            );
          })}
        </View>
        <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
          {`${formatMetricValue(series.minValue, goal.metric_unit)} – ${formatMetricValue(series.maxValue, goal.metric_unit)}`}
        </Text>
      </View>

      <View
        style={{
          width: '100%',
          height: PLOT_HEIGHT + 28,
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          paddingHorizontal: spacing.sm,
          paddingTop: spacing.sm,
          paddingBottom: spacing.xs,
          overflow: 'hidden',
        }}
      >
        <View
          onLayout={(e) => {
            const w = e.nativeEvent.layout.width;
            if (w > 0 && Math.abs(w - plotWidth) > 4) setPlotWidth(w);
          }}
          style={{ position: 'relative', height: PLOT_HEIGHT, width: '100%' }}
        >
          {/* Grid lines */}
          <View
            style={{
              position: 'absolute',
              left: 0,
              right: 0,
              top: 0,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          />
          <View
            style={{
              position: 'absolute',
              left: 0,
              right: 0,
              top: PLOT_HEIGHT / 2,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          />
          <View
            style={{
              position: 'absolute',
              left: 0,
              right: 0,
              bottom: 0,
              borderTopWidth: 1,
              borderTopColor: colors.border,
            }}
          />

          {/* Target dashed reference line (segmented Views render reliably on iOS + Web) */}
          {series.targetPct !== null ? (
            <DashedLine
              color={colors.success}
              count={Math.max(12, Math.ceil(plotWidth / 10))}
              style={{
                position: 'absolute',
                left: 0,
                right: 0,
                bottom: `${series.targetPct}%`,
              }}
            />
          ) : null}

          {/* Points & vertical guides */}
          <View
            style={{
              flex: 1,
              flexDirection: 'row',
              alignItems: 'flex-end',
              justifyContent: 'space-around',
              width: '100%',
              height: PLOT_HEIGHT,
            }}
          >
            {series.points.map((pt) => {
              const selected = selectedPoint?.id === pt.id;
              return (
                <Pressable
                  key={pt.id}
                  accessibilityRole="button"
                  accessibilityLabel={`${pt.label}: ${formatMetricValue(pt.value, goal.metric_unit)}`}
                  onPress={() => setSelectedId(pt.id)}
                  style={{
                    flex: 1,
                    height: PLOT_HEIGHT,
                    alignItems: 'center',
                    justifyContent: 'flex-end',
                    minWidth: 0,
                  }}
                >
                  <View
                    style={{
                      width: 2,
                      height: `${pt.heightPct}%`,
                      backgroundColor: pt.measured ? colors.accentSoft : colors.warningSoft,
                      borderRadius: 1,
                    }}
                  />
                  <View
                    style={{
                      position: 'absolute',
                      bottom: `${pt.heightPct}%`,
                      marginBottom: -6,
                      width: selected ? 14 : 11,
                      height: selected ? 14 : 11,
                      borderRadius: 999,
                      backgroundColor: pt.measured ? colors.accent : colors.surface,
                      borderWidth: 2,
                      borderColor: pt.measured
                        ? selected
                          ? colors.text
                          : colors.surface
                        : colors.warning,
                    }}
                  />
                </Pressable>
              );
            })}
          </View>
        </View>

        {/* Compact X-axis labels */}
        <View
          style={{
            flexDirection: 'row',
            justifyContent: 'space-around',
            width: '100%',
            paddingTop: 4,
          }}
        >
          {series.points.map((pt) => (
            <Text
              key={`lbl-${pt.id}`}
              numberOfLines={1}
              style={{
                flex: 1,
                fontSize: 10,
                fontWeight: '600',
                textAlign: 'center',
                color: pt.measured ? colors.textMuted : colors.warning,
              }}
            >
              {pt.label}
            </Text>
          ))}
        </View>
      </View>

      {/* Legend */}
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm, alignItems: 'center' }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
          <View
            style={{ width: 8, height: 8, borderRadius: 999, backgroundColor: colors.accent }}
          />
          <Text style={[typography.caption, { color: colors.textMuted }]}>Hub-measured</Text>
        </View>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
          <View
            style={{
              width: 8,
              height: 8,
              borderRadius: 999,
              borderWidth: 2,
              borderColor: colors.warning,
              backgroundColor: colors.surface,
            }}
          />
          <Text style={[typography.caption, { color: colors.textMuted }]}>Hypothesis</Text>
        </View>
        {goal.target_value !== null && goal.target_value !== undefined ? (
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
            <DashedLine color={colors.success} count={3} dashWidth={4} gap={2} thickness={2} style={{ width: 16 }} />
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {`Target ${formatMetricValue(goal.target_value, goal.metric_unit)}`}
            </Text>
          </View>
        ) : null}
      </View>

      {/* Selected checkpoint detail */}
      {selectedPoint ? (
        <View
          style={{
            padding: spacing.sm,
            borderRadius: radius.md,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
            gap: 3,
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
            <Text style={[typography.caption, typography.tabular, { color: colors.text, fontWeight: '700' }]}>
              {`${selectedPoint.label} · ${formatMetricValue(selectedPoint.value, goal.metric_unit)} (${selectedPoint.measured ? 'hub-measured' : 'hypothesis'})`}
            </Text>
            <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
              {shortSha(selectedPoint.commitSha)}
            </Text>
          </View>
          {selectedPoint.summary ? (
            <Text style={[typography.caption, { color: colors.textSecondary }]}>
              {selectedPoint.summary}
            </Text>
          ) : null}
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {`Recorded by ${selectedPoint.recordedBy}${selectedPoint.measured ? '' : ' · does not move progress'}`}
          </Text>
        </View>
      ) : null}
    </View>
  );
}
