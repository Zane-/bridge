import * as Haptics from 'expo-haptics';
import React, { useMemo, useState } from 'react';
import { Platform, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { useTabBarBottomInset } from '@/components/tab-screen-frame';
import {
  computeJsonDiffLines,
  filterStepDiffs,
  formatCostDelta,
  formatDurationCompact,
  formatDurationDelta,
  formatRunShortId,
  formatRunStateLabel,
  formatTokensCompact,
  formatTokensDelta,
  formatUsdCompact,
  getDeltaTone,
  type JsonDiffLine,
  STEP_DIFF_STATUS_META,
  summarizeJsonDiff,
  summarizeStepDiffCounts,
} from '@/lib/flow-diff-helpers';
import { FLOW_STATE_META } from '@/lib/flows-helpers';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { FlowRunDiff, FlowStepDiff, FlowStepState, StepDiffStatus } from '@/types/flows';

export interface FlowRunDiffViewProps {
  diff: FlowRunDiff;
  isDesktop: boolean;
  loading?: boolean;
  onBack: () => void;
  onSwapRuns: () => void;
  onOpenRun: (runId: string) => void;
}

type StepPayloadTab = 'outputs' | 'inputs';

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function stepStateMeta(state?: FlowStepState | null): { label: string; tone: BadgeTone } {
  if (!state) return { label: 'Not Run', tone: 'muted' };
  const meta = FLOW_STATE_META[state];
  if (!meta) return { label: state, tone: 'neutral' };
  return { label: meta.label, tone: meta.tone };
}

function statusBorderColor(
  status: StepDiffStatus,
  colors: ReturnType<typeof useAppTheme>['colors'],
): string {
  switch (status) {
    case 'branch_diverged':
    case 'removed':
      return colors.dangerBorder;
    case 'added':
      return colors.successBorder;
    case 'status_changed':
      return colors.warningBorder;
    case 'output_changed':
      return colors.accentBorder;
    case 'unchanged':
    default:
      return colors.border;
  }
}

function deltaToneColor(
  tone: ReturnType<typeof getDeltaTone>,
  colors: ReturnType<typeof useAppTheme>['colors'],
): string {
  switch (tone) {
    case 'success':
      return colors.success;
    case 'warning':
      return colors.warning;
    case 'danger':
      return colors.danger;
    case 'neutral':
    default:
      return colors.textSecondary;
  }
}

interface JsonDiffTableProps {
  lines: JsonDiffLine[];
  isDesktop: boolean;
  baseLabel: string;
  targetLabel: string;
  changesOnly: boolean;
  emptyLabel: string;
}

function JsonDiffTable({
  lines,
  isDesktop,
  baseLabel,
  targetLabel,
  changesOnly,
  emptyLabel,
}: JsonDiffTableProps) {
  const { colors } = useAppTheme();

  const visibleLines = useMemo(
    () => (changesOnly ? lines.filter((l) => l.kind !== 'unchanged') : lines),
    [changesOnly, lines],
  );

  if (lines.length === 0) {
    return (
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.sm,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          backgroundColor: colors.codeBg,
          alignItems: 'center',
        }}
      >
        <Text style={[typography.caption, { color: colors.textMuted }]}>{emptyLabel}</Text>
      </View>
    );
  }

  if (visibleLines.length === 0) {
    return (
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.sm,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          backgroundColor: colors.codeBg,
          alignItems: 'center',
        }}
      >
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          All {lines.length} field{lines.length === 1 ? '' : 's'} identical between Base and Target.
        </Text>
      </View>
    );
  }

  if (isDesktop) {
    return (
      <View
        style={{
          borderRadius: radius.sm,
          borderWidth: 1,
          borderColor: colors.border,
          backgroundColor: colors.codeBg,
          overflow: 'hidden',
        }}
      >
        {/* Column Header */}
        <View
          style={{
            flexDirection: 'row',
            borderBottomWidth: 1,
            borderBottomColor: colors.border,
            backgroundColor: colors.surfaceMuted,
          }}
        >
          <View
            style={{
              flex: 1,
              minWidth: 0,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRightWidth: 1,
              borderRightColor: colors.border,
            }}
          >
            <Text
              numberOfLines={1}
              style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}
            >
              − Base ({baseLabel})
            </Text>
          </View>
          <View
            style={{
              flex: 1,
              minWidth: 0,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
            }}
          >
            <Text
              numberOfLines={1}
              style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}
            >
              + Target ({targetLabel})
            </Text>
          </View>
        </View>

        {/* Side-by-side Diff Rows */}
        {visibleLines.map((line, idx) => {
          const baseRemoved = line.kind === 'removed' || line.kind === 'changed';
          const targetAdded = line.kind === 'added' || line.kind === 'changed';
          const isLast = idx === visibleLines.length - 1;

          return (
            <View
              key={`${line.path}-${idx}`}
              style={{
                flexDirection: 'row',
                borderBottomWidth: isLast ? 0 : 1,
                borderBottomColor: colors.borderSubtle,
              }}
            >
              {/* Base Cell */}
              <View
                style={{
                  flex: 1,
                  minWidth: 0,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 6,
                  borderRightWidth: 1,
                  borderRightColor: colors.borderSubtle,
                  backgroundColor: baseRemoved ? colors.dangerSoft : 'transparent',
                }}
              >
                {line.baseValue !== undefined ? (
                  <Text
                    selectable
                    style={[
                      typography.mono,
                      {
                        fontSize: 12,
                        lineHeight: 17,
                        color: baseRemoved ? colors.danger : colors.textSecondary,
                      },
                    ]}
                  >
                    {baseRemoved ? '− ' : '  '}
                    <Text style={{ fontWeight: '700' }}>{line.path}</Text>
                    {': '}
                    {line.baseValue}
                  </Text>
                ) : (
                  <Text style={[typography.mono, { fontSize: 11.5, color: colors.textMuted }]}>
                    {'  '}
                    {line.path}: —
                  </Text>
                )}
              </View>

              {/* Target Cell */}
              <View
                style={{
                  flex: 1,
                  minWidth: 0,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 6,
                  backgroundColor: targetAdded ? colors.successSoft : 'transparent',
                }}
              >
                {line.targetValue !== undefined ? (
                  <Text
                    selectable
                    style={[
                      typography.mono,
                      {
                        fontSize: 12,
                        lineHeight: 17,
                        color: targetAdded ? colors.success : colors.textSecondary,
                      },
                    ]}
                  >
                    {targetAdded ? '+ ' : '  '}
                    <Text style={{ fontWeight: '700' }}>{line.path}</Text>
                    {': '}
                    {line.targetValue}
                  </Text>
                ) : (
                  <Text style={[typography.mono, { fontSize: 11.5, color: colors.textMuted }]}>
                    {'  '}
                    {line.path}: —
                  </Text>
                )}
              </View>
            </View>
          );
        })}
      </View>
    );
  }

  // Mobile-first stacked unified diff lines
  return (
    <View
      style={{
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: colors.border,
        backgroundColor: colors.codeBg,
        overflow: 'hidden',
      }}
    >
      {visibleLines.map((line, idx) => {
        const isLast = idx === visibleLines.length - 1;
        return (
          <View
            key={`${line.path}-${idx}`}
            style={{
              borderBottomWidth: isLast ? 0 : 1,
              borderBottomColor: colors.borderSubtle,
            }}
          >
            {line.kind === 'changed' ? (
              <>
                <View
                  style={{
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 5,
                    backgroundColor: colors.dangerSoft,
                  }}
                >
                  <Text
                    selectable
                    style={[
                      typography.mono,
                      { fontSize: 11.5, lineHeight: 16, color: colors.danger },
                    ]}
                  >
                    {'− '}
                    <Text style={{ fontWeight: '700' }}>{line.path}</Text>
                    {': '}
                    {line.baseValue}
                  </Text>
                </View>
                <View
                  style={{
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 5,
                    backgroundColor: colors.successSoft,
                  }}
                >
                  <Text
                    selectable
                    style={[
                      typography.mono,
                      { fontSize: 11.5, lineHeight: 16, color: colors.success },
                    ]}
                  >
                    {'+ '}
                    <Text style={{ fontWeight: '700' }}>{line.path}</Text>
                    {': '}
                    {line.targetValue}
                  </Text>
                </View>
              </>
            ) : line.kind === 'removed' ? (
              <View
                style={{
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 5,
                  backgroundColor: colors.dangerSoft,
                }}
              >
                <Text
                  selectable
                  style={[
                    typography.mono,
                    { fontSize: 11.5, lineHeight: 16, color: colors.danger },
                  ]}
                >
                  {'− '}
                  <Text style={{ fontWeight: '700' }}>{line.path}</Text>
                  {': '}
                  {line.baseValue}
                </Text>
              </View>
            ) : line.kind === 'added' ? (
              <View
                style={{
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 5,
                  backgroundColor: colors.successSoft,
                }}
              >
                <Text
                  selectable
                  style={[
                    typography.mono,
                    { fontSize: 11.5, lineHeight: 16, color: colors.success },
                  ]}
                >
                  {'+ '}
                  <Text style={{ fontWeight: '700' }}>{line.path}</Text>
                  {': '}
                  {line.targetValue}
                </Text>
              </View>
            ) : (
              <View
                style={{
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 5,
                }}
              >
                <Text
                  selectable
                  style={[
                    typography.mono,
                    { fontSize: 11.5, lineHeight: 16, color: colors.textSecondary },
                  ]}
                >
                  {'  '}
                  <Text style={{ fontWeight: '700' }}>{line.path}</Text>
                  {': '}
                  {line.targetValue ?? line.baseValue}
                </Text>
              </View>
            )}
          </View>
        );
      })}
    </View>
  );
}

interface StepDiffCardProps {
  step: FlowStepDiff;
  isDivergencePoint: boolean;
  isDesktop: boolean;
  expanded: boolean;
  baseRunId: string;
  targetRunId: string;
  onToggleExpand: () => void;
  onOpenRun: (runId: string) => void;
}

function StepDiffCard({
  step,
  isDivergencePoint,
  isDesktop,
  expanded,
  baseRunId,
  targetRunId,
  onToggleExpand,
  onOpenRun,
}: StepDiffCardProps) {
  const { colors } = useAppTheme();
  const outputLines = useMemo(
    () => computeJsonDiffLines(step.base_output, step.target_output),
    [step.base_output, step.target_output],
  );
  const inputLines = useMemo(
    () => computeJsonDiffLines(step.base_inputs ?? undefined, step.target_inputs ?? undefined),
    [step.base_inputs, step.target_inputs],
  );
  const outputSummary = useMemo(() => summarizeJsonDiff(outputLines), [outputLines]);
  const inputSummary = useMemo(() => summarizeJsonDiff(inputLines), [inputLines]);

  const [payloadTab, setPayloadTab] = useState<StepPayloadTab>(() =>
    !outputSummary.hasChanges && inputSummary.hasChanges ? 'inputs' : 'outputs',
  );
  const [changesOnly, setChangesOnly] = useState(true);

  const statusMeta = STEP_DIFF_STATUS_META[step.status] ?? STEP_DIFF_STATUS_META.unchanged;
  const baseSt = stepStateMeta(step.base_state);
  const targetSt = stepStateMeta(step.target_state);

  const computedDurationDelta =
    typeof step.duration_delta_ms === 'number' && Number.isFinite(step.duration_delta_ms)
      ? step.duration_delta_ms
      : (step.target_duration_ms ?? 0) - (step.base_duration_ms ?? 0);
  const durationDeltaLabel = formatDurationDelta(computedDurationDelta);
  const durationTone = getDeltaTone(computedDurationDelta, { lowerIsBetter: true });

  const totalDiffCount =
    outputSummary.added +
    outputSummary.removed +
    outputSummary.changed +
    inputSummary.added +
    inputSummary.removed +
    inputSummary.changed;

  const activeLines = payloadTab === 'outputs' ? outputLines : inputLines;
  const activeSummary = payloadTab === 'outputs' ? outputSummary : inputSummary;
  const changedPaths = Array.isArray(step.changed_paths) ? step.changed_paths : [];

  return (
    <View
      style={{
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: isDivergencePoint
          ? colors.dangerBorder
          : statusBorderColor(step.status, colors),
        backgroundColor: colors.surface,
        overflow: 'hidden',
      }}
    >
      {/* Tappable Card Header */}
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`${expanded ? 'Collapse' : 'Expand'} diff for ${step.step_name || step.step_id}`}
        accessibilityState={{ expanded }}
        onPress={() => {
          selectionHaptic();
          onToggleExpand();
        }}
        style={({ pressed }) => ({
          padding: spacing.md,
          gap: spacing.sm,
          backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
        })}
      >
        {/* Top Row: Step Title + Status Pill */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
          }}
        >
          <View style={{ flex: 1, minWidth: 160, gap: 2 }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                flexWrap: 'wrap',
                gap: 6,
                flex: 1,
                minWidth: 0,
              }}
            >
              <Text
                numberOfLines={1}
                style={[typography.headline, { color: colors.text, fontSize: 15, flexShrink: 1 }]}
              >
                {step.step_name || step.step_id}
              </Text>
              {isDivergencePoint ? (
                <Badge label="Diverged Here" tone="danger" icon="code-branch" />
              ) : null}
            </View>
            <Text
              numberOfLines={1}
              style={[typography.mono, { fontSize: 11.5, color: colors.textMuted }]}
            >
              {step.step_id} · {step.block_id}
            </Text>
          </View>

          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 6,
              flexShrink: 1,
              minWidth: 0,
            }}
          >
            <Badge label={statusMeta.label} tone={statusMeta.tone} />
            <Icon
              name={expanded ? 'chevron-up' : 'chevron-down'}
              size={15}
              color={colors.textMuted}
            />
          </View>
        </View>

        {/* State Transition + Duration Delta Row */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 6,
              flex: 1,
              minWidth: 0,
            }}
          >
            <Badge label={baseSt.label} tone={baseSt.tone} />
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
              →
            </Text>
            <Badge label={targetSt.label} tone={targetSt.tone} />
          </View>

          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <Text
              style={[
                typography.mono,
                typography.tabular,
                { fontSize: 11.5, color: colors.textMuted },
              ]}
            >
              {step.base_duration_ms !== null && step.base_duration_ms !== undefined
                ? formatDurationCompact(step.base_duration_ms)
                : '—'}{' '}
              →{' '}
              {step.target_duration_ms !== null && step.target_duration_ms !== undefined
                ? formatDurationCompact(step.target_duration_ms)
                : '—'}
            </Text>
            <View
              style={{
                paddingHorizontal: 7,
                paddingVertical: 2,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor:
                  durationTone === 'success'
                    ? colors.successBorder
                    : durationTone === 'warning'
                      ? colors.warningBorder
                      : colors.neutralBorder,
                backgroundColor:
                  durationTone === 'success'
                    ? colors.successSoft
                    : durationTone === 'warning'
                      ? colors.warningSoft
                      : colors.neutralSoft,
              }}
            >
              <Text
                style={[
                  typography.mono,
                  typography.tabular,
                  {
                    fontSize: 11,
                    fontWeight: '700',
                    color: deltaToneColor(durationTone, colors),
                  },
                ]}
              >
                {durationDeltaLabel}
              </Text>
            </View>
          </View>
        </View>

        {/* Optional Summary / Changed Paths Preview */}
        {step.summary ? (
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
            {step.summary}
          </Text>
        ) : null}

        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: 6,
          }}
        >
          <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>
            {totalDiffCount > 0
              ? `${totalDiffCount} JSON field change${totalDiffCount === 1 ? '' : 's'}${
                  changedPaths.length > 0
                    ? ` (${changedPaths.slice(0, 3).join(', ')}${changedPaths.length > 3 ? ` +${changedPaths.length - 3}` : ''})`
                    : ''
                }`
              : 'Tap to inspect inputs & outputs'}
          </Text>
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
            {expanded ? 'Hide Diff' : 'Inspect Diff'}
          </Text>
        </View>
      </Pressable>

      {/* Expanded JSON Input/Output Diff Panel */}
      {expanded ? (
        <View
          style={{
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
            padding: spacing.md,
            gap: spacing.sm + 2,
            backgroundColor: colors.surfaceRaised,
          }}
        >
          {/* Controls Row: Outputs / Inputs Tabs + Changes Only Toggle */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <View
              accessibilityRole="tablist"
              style={{
                flexDirection: 'row',
                backgroundColor: colors.canvas,
                borderRadius: radius.sm + 2,
                borderWidth: 1,
                borderColor: colors.border,
                padding: 2,
                gap: 2,
              }}
            >
              {(
                [
                  {
                    key: 'outputs' as const,
                    label: `Outputs${outputSummary.hasChanges ? ` (${outputSummary.added + outputSummary.removed + outputSummary.changed})` : ''}`,
                  },
                  {
                    key: 'inputs' as const,
                    label: `Inputs${inputSummary.hasChanges ? ` (${inputSummary.added + inputSummary.removed + inputSummary.changed})` : ''}`,
                  },
                ] as const
              ).map((tab) => {
                const active = payloadTab === tab.key;
                return (
                  <Pressable
                    key={tab.key}
                    accessibilityRole="tab"
                    accessibilityState={{ selected: active }}
                    onPress={() => {
                      selectionHaptic();
                      setPayloadTab(tab.key);
                    }}
                    style={{
                      paddingHorizontal: spacing.sm + 4,
                      minHeight: 30,
                      borderRadius: radius.xs + 1,
                      backgroundColor: active ? colors.accentSoft : 'transparent',
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : 'transparent',
                      alignItems: 'center',
                      justifyContent: 'center',
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '600',
                        },
                      ]}
                    >
                      {tab.label}
                    </Text>
                  </Pressable>
                );
              })}
            </View>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel={changesOnly ? 'Show all JSON fields' : 'Show changed fields only'}
              onPress={() => {
                selectionHaptic();
                setChangesOnly((prev) => !prev);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 30,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: changesOnly ? colors.accentBorder : colors.border,
                backgroundColor: changesOnly ? colors.accentSoft : colors.canvas,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Icon
                name="filter"
                size={12}
                color={changesOnly ? colors.accent : colors.textMuted}
              />
              <Text
                style={[
                  typography.caption,
                  {
                    color: changesOnly ? colors.accent : colors.textSecondary,
                    fontWeight: '600',
                  },
                ]}
              >
                {changesOnly
                  ? `Changes Only (${activeSummary.added + activeSummary.removed + activeSummary.changed})`
                  : `All Fields (${activeSummary.total})`}
              </Text>
            </Pressable>
          </View>

          {/* Diff Lines */}
          <JsonDiffTable
            lines={activeLines}
            isDesktop={isDesktop}
            baseLabel={formatRunShortId(baseRunId, 14)}
            targetLabel={formatRunShortId(targetRunId, 14)}
            changesOnly={changesOnly && activeSummary.hasChanges}
            emptyLabel={
              payloadTab === 'outputs'
                ? 'No step output recorded in either run.'
                : 'No resolved step inputs recorded in either run.'
            }
          />

          {/* Quick Actions to Open Either Run in Replay Inspector */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'flex-end',
              flexWrap: 'wrap',
              gap: spacing.sm,
              paddingTop: 2,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Inspect Base run ${baseRunId}`}
              onPress={() => {
                selectionHaptic();
                onOpenRun(baseRunId);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 32,
                paddingHorizontal: spacing.sm + 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.surfaceMuted : colors.surface,
              })}
            >
              <Icon name="external-link" size={12} color={colors.textSecondary} />
              <Text
                style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}
              >
                Inspect Base
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Inspect Target run ${targetRunId}`}
              onPress={() => {
                selectionHaptic();
                onOpenRun(targetRunId);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 32,
                paddingHorizontal: spacing.sm + 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: pressed ? colors.surfaceMuted : colors.accentSoft,
              })}
            >
              <Icon name="external-link" size={12} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                Inspect Target
              </Text>
            </Pressable>
          </View>
        </View>
      ) : null}
    </View>
  );
}

export function FlowRunDiffView({
  diff,
  isDesktop,
  loading = false,
  onBack,
  onSwapRuns,
  onOpenRun,
}: FlowRunDiffViewProps) {
  const { colors } = useAppTheme();
  const tabBarInset = useTabBarBottomInset();

  const [onlyChangedSteps, setOnlyChangedSteps] = useState(false);
  const [expandedStepIds, setExpandedStepIds] = useState<Set<string>>(() => new Set());

  const steps = Array.isArray(diff.steps) ? diff.steps : [];
  const stepCounts = useMemo(() => summarizeStepDiffCounts(steps), [steps]);
  const visibleSteps = useMemo(
    () => filterStepDiffs(steps, onlyChangedSteps),
    [onlyChangedSteps, steps],
  );

  const baseStateMeta = FLOW_STATE_META[diff.base_run.status] ?? FLOW_STATE_META.queued;
  const targetStateMeta = FLOW_STATE_META[diff.target_run.status] ?? FLOW_STATE_META.queued;

  const durationTone = getDeltaTone(diff.duration_delta_ms, { lowerIsBetter: true });
  const tokensTone = getDeltaTone(diff.tokens_delta, { lowerIsBetter: true });
  const costTone = getDeltaTone(diff.cost_delta_usd, { lowerIsBetter: true });

  const flowTitle =
    diff.base_run.flow_name || diff.target_run.flow_name || diff.base_run.flow_id || 'Flow';

  const allExpanded =
    visibleSteps.length > 0 && visibleSteps.every((s) => expandedStepIds.has(s.step_id));

  const toggleStep = (stepId: string) => {
    setExpandedStepIds((prev) => {
      const next = new Set(prev);
      if (next.has(stepId)) next.delete(stepId);
      else next.add(stepId);
      return next;
    });
  };

  const handleToggleAll = () => {
    selectionHaptic();
    if (allExpanded) {
      setExpandedStepIds(new Set());
    } else {
      setExpandedStepIds(new Set(visibleSteps.map((s) => s.step_id)));
    }
  };

  const handleFocusDivergedStep = () => {
    if (!diff.diverged_at_step_id) return;
    selectionHaptic();
    const targetId = diff.diverged_at_step_id;
    setExpandedStepIds((prev) => {
      const next = new Set(prev);
      next.add(targetId);
      return next;
    });
  };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Top Header Bar */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          paddingHorizontal: spacing.lg,
          paddingVertical: spacing.sm + 2,
          gap: spacing.sm,
        }}
      >
        {/* Row 1: Back + Title + Swap Button */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
              flex: 1,
              minWidth: 180,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Back"
              onPress={() => {
                selectionHaptic();
                onBack();
              }}
              style={({ pressed }) => ({
                width: 36,
                height: 36,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                alignItems: 'center',
                justifyContent: 'center',
              })}
            >
              <Icon name="chevron-left" size={16} color={colors.text} />
            </Pressable>

            <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <Icon name="diff" size={16} color={colors.accent} />
                <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                  Compare Runs
                </Text>
              </View>
              <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                {flowTitle}
              </Text>
            </View>
          </View>

          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Swap base and target runs"
            disabled={loading}
            onPress={() => {
              selectionHaptic();
              onSwapRuns();
            }}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              minHeight: 34,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
              opacity: loading ? 0.55 : 1,
            })}
          >
            <Icon name="sort" size={14} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              Swap
            </Text>
          </Pressable>
        </View>

        {/* Row 2: Base Run Pill vs Target Run Pill */}
        <View
          style={{
            flexDirection: isDesktop ? 'row' : 'column',
            alignItems: isDesktop ? 'center' : 'stretch',
            gap: spacing.sm,
          }}
        >
          {/* Base Run Pill */}
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={`Open Base run ${diff.base_run.id}`}
            onPress={() => {
              selectionHaptic();
              onOpenRun(diff.base_run.id);
            }}
            style={({ pressed }) => ({
              flex: isDesktop ? 1 : undefined,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: 6,
              paddingHorizontal: spacing.sm + 4,
              paddingVertical: spacing.xs + 3,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
            })}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                flexWrap: 'wrap',
                gap: 6,
                flex: 1,
                minWidth: 0,
              }}
            >
              <Badge
                label={`Base · ${formatRunStateLabel(diff.base_run.status)}`}
                tone={baseStateMeta.tone}
              />
              {diff.base_run.is_dry_run ? (
                <Badge label="Dry Run" tone="accent" icon="shield" />
              ) : null}
              <Text
                numberOfLines={1}
                style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary }]}
              >
                {formatRunShortId(diff.base_run.id)}
              </Text>
            </View>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
              <RelativeTime
                iso={diff.base_run.started_at}
                style={[typography.caption, { fontSize: 11, color: colors.textMuted }]}
              />
              <Icon name="external-link" size={12} color={colors.textMuted} />
            </View>
          </Pressable>

          {isDesktop ? (
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
              vs
            </Text>
          ) : null}

          {/* Target Run Pill */}
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={`Open Target run ${diff.target_run.id}`}
            onPress={() => {
              selectionHaptic();
              onOpenRun(diff.target_run.id);
            }}
            style={({ pressed }) => ({
              flex: isDesktop ? 1 : undefined,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: 6,
              paddingHorizontal: spacing.sm + 4,
              paddingVertical: spacing.xs + 3,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              backgroundColor: pressed ? colors.surfaceRaised : colors.accentSoft,
            })}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                flexWrap: 'wrap',
                gap: 6,
                flex: 1,
                minWidth: 0,
              }}
            >
              <Badge
                label={`Target · ${formatRunStateLabel(diff.target_run.status)}`}
                tone={targetStateMeta.tone}
              />
              {diff.target_run.is_dry_run ? (
                <Badge label="Dry Run" tone="accent" icon="shield" />
              ) : null}
              <Text
                numberOfLines={1}
                style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary }]}
              >
                {formatRunShortId(diff.target_run.id)}
              </Text>
            </View>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
              <RelativeTime
                iso={diff.target_run.started_at}
                style={[typography.caption, { fontSize: 11, color: colors.textMuted }]}
              />
              <Icon name="external-link" size={12} color={colors.accent} />
            </View>
          </Pressable>
        </View>
      </View>

      {/* Scrollable Body */}
      <ScrollView
        style={{ flex: 1 }}
        scrollIndicatorInsets={{ bottom: isDesktop ? 0 : tabBarInset }}
        contentContainerStyle={{
          padding: spacing.lg,
          gap: spacing.md,
          paddingBottom: isDesktop ? spacing.xxl : Math.max(spacing.xxl * 2, tabBarInset + 24),
        }}
      >
        {loading ? (
          <View style={{ paddingVertical: spacing.xxl, alignItems: 'center' }}>
            <BridgeLoader framed label="Computing run diff…" />
          </View>
        ) : (
          <>
            {/* Delta KPI Strip */}
            <View
              style={{
                flexDirection: 'row',
                flexWrap: 'wrap',
                gap: spacing.sm,
              }}
            >
              {/* Status Transition KPI */}
              <View
                style={{
                  flex: 1,
                  minWidth: isDesktop ? 180 : 152,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: diff.status_changed ? colors.warningBorder : colors.border,
                  backgroundColor: colors.surface,
                  gap: 4,
                }}
              >
                <Text style={[typography.sectionTitle, { fontSize: 11, color: colors.textMuted }]}>
                  Status
                </Text>
                <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 4 }}>
                  <Text
                    style={[
                      typography.headline,
                      {
                        fontSize: 14,
                        color: diff.status_changed ? colors.text : colors.textSecondary,
                      },
                    ]}
                  >
                    {formatRunStateLabel(diff.base_run.status)} →{' '}
                    {formatRunStateLabel(diff.target_run.status)}
                  </Text>
                </View>
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                  {diff.status_changed ? 'Outcome changed' : 'Outcome unchanged'}
                </Text>
              </View>

              {/* Duration Delta KPI */}
              <View
                style={{
                  flex: 1,
                  minWidth: isDesktop ? 160 : 140,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                  gap: 4,
                }}
              >
                <Text style={[typography.sectionTitle, { fontSize: 11, color: colors.textMuted }]}>
                  Duration Δ
                </Text>
                <Text
                  style={[
                    typography.mono,
                    typography.tabular,
                    {
                      fontSize: 16,
                      fontWeight: '700',
                      color: deltaToneColor(durationTone, colors),
                    },
                  ]}
                >
                  {formatDurationDelta(diff.duration_delta_ms)}
                </Text>
                <Text
                  style={[
                    typography.mono,
                    typography.tabular,
                    { fontSize: 11, color: colors.textMuted },
                  ]}
                >
                  {formatDurationCompact(diff.base_run.duration_ms)} →{' '}
                  {formatDurationCompact(diff.target_run.duration_ms)}
                </Text>
              </View>

              {/* Tokens Delta KPI */}
              <View
                style={{
                  flex: 1,
                  minWidth: isDesktop ? 160 : 140,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                  gap: 4,
                }}
              >
                <Text style={[typography.sectionTitle, { fontSize: 11, color: colors.textMuted }]}>
                  Tokens Δ
                </Text>
                <Text
                  style={[
                    typography.mono,
                    typography.tabular,
                    {
                      fontSize: 16,
                      fontWeight: '700',
                      color: deltaToneColor(tokensTone, colors),
                    },
                  ]}
                >
                  {formatTokensDelta(diff.tokens_delta)}
                </Text>
                <Text
                  style={[
                    typography.mono,
                    typography.tabular,
                    { fontSize: 11, color: colors.textMuted },
                  ]}
                >
                  {formatTokensCompact(diff.base_run.total_tokens)} →{' '}
                  {formatTokensCompact(diff.target_run.total_tokens)}
                </Text>
              </View>

              {/* Cost Delta KPI */}
              <View
                style={{
                  flex: 1,
                  minWidth: isDesktop ? 160 : 140,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                  gap: 4,
                }}
              >
                <Text style={[typography.sectionTitle, { fontSize: 11, color: colors.textMuted }]}>
                  Cost Δ
                </Text>
                <Text
                  style={[
                    typography.mono,
                    typography.tabular,
                    {
                      fontSize: 16,
                      fontWeight: '700',
                      color: deltaToneColor(costTone, colors),
                    },
                  ]}
                >
                  {formatCostDelta(diff.cost_delta_usd)}
                </Text>
                <Text
                  style={[
                    typography.mono,
                    typography.tabular,
                    { fontSize: 11, color: colors.textMuted },
                  ]}
                >
                  {formatUsdCompact(diff.base_run.cost_usd)} →{' '}
                  {formatUsdCompact(diff.target_run.cost_usd)}
                </Text>
              </View>
            </View>

            {/* Branch Divergence Callout Pill */}
            {diff.diverged_at_step_id ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Expand diverged step ${diff.diverged_at_step_id}`}
                onPress={handleFocusDivergedStep}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.sm,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm + 2,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  backgroundColor: colors.dangerSoft,
                  opacity: pressed ? 0.85 : 1,
                })}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: spacing.xs + 2,
                    flex: 1,
                    minWidth: 0,
                  }}
                >
                  <Icon name="code-branch" size={15} color={colors.danger} />
                  <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                    Diverged at
                  </Text>
                  <Badge label={diff.diverged_at_step_id} tone="danger" mono />
                </View>
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                  Expand Step
                </Text>
              </Pressable>
            ) : null}

            {/* Step List Controls: All vs Changed Only + Expand/Collapse All */}
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.sm,
              }}
            >
              <View
                accessibilityRole="tablist"
                style={{
                  flexDirection: 'row',
                  backgroundColor: colors.surface,
                  borderRadius: radius.sm + 2,
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: 3,
                  gap: 3,
                }}
              >
                {(
                  [
                    { key: false, label: `All Steps (${stepCounts.total})` },
                    { key: true, label: `Changed (${stepCounts.changedTotal})` },
                  ] as const
                ).map((opt) => {
                  const active = onlyChangedSteps === opt.key;
                  return (
                    <Pressable
                      key={String(opt.key)}
                      accessibilityRole="tab"
                      accessibilityState={{ selected: active }}
                      onPress={() => {
                        selectionHaptic();
                        setOnlyChangedSteps(opt.key);
                      }}
                      style={{
                        paddingHorizontal: spacing.md,
                        minHeight: 32,
                        borderRadius: radius.xs + 1,
                        backgroundColor: active ? colors.accentSoft : 'transparent',
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : 'transparent',
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>

              {visibleSteps.length > 0 ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={allExpanded ? 'Collapse all steps' : 'Expand all steps'}
                  onPress={handleToggleAll}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: MIN_TOUCH_TARGET - 10,
                    paddingHorizontal: spacing.sm + 4,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                  })}
                >
                  <Icon name={allExpanded ? 'chevron-up' : 'chevron-down'} size={13} color={colors.textSecondary} />
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    {allExpanded ? 'Collapse All' : 'Expand All'}
                  </Text>
                </Pressable>
              ) : null}
            </View>

            {/* Step-by-step Comparison List */}
            {visibleSteps.length === 0 ? (
              <View
                style={{
                  padding: spacing.xl,
                  borderRadius: radius.lg,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                  alignItems: 'center',
                  gap: spacing.sm,
                }}
              >
                <Icon
                  name={onlyChangedSteps ? 'check-circle' : 'diff'}
                  size={24}
                  color={onlyChangedSteps ? colors.success : colors.textMuted}
                />
                <Text style={[typography.headline, { color: colors.text }]}>
                  {onlyChangedSteps ? 'Zero Step Differences' : 'No Steps Recorded'}
                </Text>
                <Text
                  style={[
                    typography.subhead,
                    { color: colors.textMuted, textAlign: 'center', maxWidth: 340 },
                  ]}
                >
                  {onlyChangedSteps
                    ? 'Every executed step produced the same state and output across both runs.'
                    : 'Neither run recorded step events yet.'}
                </Text>
              </View>
            ) : (
              <View style={{ gap: spacing.sm + 2 }}>
                {visibleSteps.map((step, idx) => (
                  <StepDiffCard
                    key={`${step.step_id}-${idx}`}
                    step={step}
                    isDivergencePoint={
                      Boolean(diff.diverged_at_step_id) &&
                      step.step_id === diff.diverged_at_step_id
                    }
                    isDesktop={isDesktop}
                    expanded={expandedStepIds.has(step.step_id)}
                    baseRunId={diff.base_run.id}
                    targetRunId={diff.target_run.id}
                    onToggleExpand={() => toggleStep(step.step_id)}
                    onOpenRun={onOpenRun}
                  />
                ))}
              </View>
            )}
          </>
        )}
      </ScrollView>
    </View>
  );
}
