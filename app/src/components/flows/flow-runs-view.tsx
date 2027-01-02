import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useState } from 'react';
import { Platform, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { FLOW_STATE_META, formatDurationMs } from '@/lib/flows-helpers';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { FlowRunState, FlowRunSummary } from '@/types/flows';

export interface FlowRunsViewProps {
  runs: FlowRunSummary[];
  loading?: boolean;
  refreshing?: boolean;
  debuggingRunId?: string | null;
  hideFilterBar?: boolean;
  onRefresh: () => void;
  onSelectRun: (run: FlowRunSummary) => void;
  onApproveRun: (runId: string, approved: boolean) => Promise<void>;
  onDebugWithAgent: (run: FlowRunSummary, stepId?: string) => Promise<void>;
  onCompareRuns?: (baseRunId: string, targetRunId: string) => void;
}

type RunFilterKey = 'all' | 'failed' | 'waiting_approval' | 'dry_run' | 'succeeded';

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function stateIcon(state: FlowRunState): IconName {
  switch (state) {
    case 'succeeded':
      return 'check-circle';
    case 'failed':
      return 'x-circle';
    case 'waiting_approval':
    case 'waiting_event':
      return 'clock';
    case 'simulated':
      return 'shield';
    case 'running':
      return 'now';
    case 'cancelled':
      return 'close';
    default:
      return 'clock';
  }
}

function formatCost(costUsd?: number | null, tokens?: number | null): string {
  const safeUsd = Number.isFinite(costUsd) ? Number(costUsd) : 0;
  const safeTok = Number.isFinite(tokens) ? Number(tokens) : 0;
  if (safeTok <= 0 && safeUsd <= 0) return '0 tok · $0.00';
  const tokLabel = safeTok >= 1000 ? `${(safeTok / 1000).toFixed(1)}k tok` : `${safeTok} tok`;
  const usdLabel = safeUsd > 0 && safeUsd < 0.01 ? '<$0.01' : `$${safeUsd.toFixed(2)}`;
  return `${tokLabel} · ${usdLabel}`;
}

export function FlowRunsView({
  runs,
  loading = false,
  refreshing = false,
  debuggingRunId = null,
  hideFilterBar = false,
  onRefresh,
  onSelectRun,
  onApproveRun,
  onDebugWithAgent,
  onCompareRuns,
}: FlowRunsViewProps) {
  const { colors } = useAppTheme();
  const [filter, setFilter] = useState<RunFilterKey>('all');
  const [approvingId, setApprovingId] = useState<string | null>(null);
  const [compareMode, setCompareMode] = useState(false);
  const [selectedCompareIds, setSelectedCompareIds] = useState<string[]>([]);

  useEffect(() => {
    setSelectedCompareIds((prev) => {
      if (prev.length === 0) return prev;
      const validIds = new Set(runs.map((r) => r.id));
      const filtered = prev.filter((id) => validIds.has(id));
      return filtered.length === prev.length ? prev : filtered;
    });
  }, [runs]);

  const toggleCompareSelection = (runId: string) => {
    selectionHaptic();
    setSelectedCompareIds((prev) => {
      if (prev.includes(runId)) {
        return prev.filter((id) => id !== runId);
      }
      if (prev.length >= 2) {
        return [prev[0]!, runId];
      }
      return [...prev, runId];
    });
  };

  const exitCompareMode = () => {
    selectionHaptic();
    setCompareMode(false);
    setSelectedCompareIds([]);
  };

  const handleLaunchCompare = () => {
    if (!onCompareRuns || selectedCompareIds.length !== 2) return;
    selectionHaptic();
    const [baseId, targetId] = selectedCompareIds;
    setCompareMode(false);
    setSelectedCompareIds([]);
    if (baseId && targetId) {
      onCompareRuns(baseId, targetId);
    }
  };

  const counts = useMemo(() => {
    let failed = 0;
    let waiting = 0;
    let dry = 0;
    let succeeded = 0;
    for (const r of runs) {
      if (r.status === 'failed') failed += 1;
      if (r.status === 'waiting_approval') waiting += 1;
      if (r.is_dry_run) dry += 1;
      if (r.status === 'succeeded' || r.status === 'simulated') succeeded += 1;
    }
    return { all: runs.length, failed, waiting, dry, succeeded };
  }, [runs]);

  const filteredRuns = useMemo(() => {
    return runs.filter((r) => {
      switch (filter) {
        case 'failed':
          return r.status === 'failed';
        case 'waiting_approval':
          return r.status === 'waiting_approval';
        case 'dry_run':
          return r.is_dry_run;
        case 'succeeded':
          return r.status === 'succeeded' || r.status === 'simulated';
        case 'all':
        default:
          return true;
      }
    });
  }, [filter, runs]);

  const filterOptions: Array<{ key: RunFilterKey; label: string; count: number }> = [
    { key: 'all', label: 'All', count: counts.all },
    { key: 'failed', label: 'Failed', count: counts.failed },
    { key: 'waiting_approval', label: 'Waiting Approval', count: counts.waiting },
    { key: 'dry_run', label: 'Dry Runs', count: counts.dry },
    { key: 'succeeded', label: 'Succeeded', count: counts.succeeded },
  ];

  const handleQuickApprove = async (runId: string, approved: boolean) => {
    if (approvingId) return;
    selectionHaptic();
    setApprovingId(runId);
    try {
      await onApproveRun(runId, approved);
    } finally {
      setApprovingId(null);
    }
  };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Filter Pill Bar */}
      {!hideFilterBar ? (
        <View
          style={{
            borderBottomWidth: 1,
            borderBottomColor: colors.borderSubtle,
            backgroundColor: colors.surface,
          }}
        >
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            contentContainerStyle={{
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm + 2,
              gap: spacing.xs + 2,
              alignItems: 'center',
            }}
          >
            {filterOptions.map((opt) => {
              const active = filter === opt.key;
              return (
                <Pressable
                  key={opt.key}
                  accessibilityRole="tab"
                  accessibilityState={{ selected: active }}
                  onPress={() => {
                    selectionHaptic();
                    setFilter(opt.key);
                  }}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.full,
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : colors.border,
                    backgroundColor: active ? colors.accentSoft : colors.canvas,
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
                  <Text
                    style={[
                      typography.mono,
                      typography.tabular,
                      {
                        fontSize: 11,
                        color: active ? colors.accent : colors.textMuted,
                      },
                    ]}
                  >
                    {opt.count}
                  </Text>
                </Pressable>
              );
            })}
          </ScrollView>
        </View>
      ) : null}

      {/* Compare Runs Action Bar */}
      {onCompareRuns && (runs.length >= 2 || compareMode) ? (
        <View
          testID="runs-compare-bar"
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs + 2,
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.xs + 3,
            borderBottomWidth: 1,
            borderBottomColor: compareMode ? colors.accentBorder : colors.borderSubtle,
            backgroundColor: compareMode ? colors.accentSoft : colors.surface,
          }}
        >
          {compareMode ? (
            <>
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
                <Icon name="diff" size={14} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                  Select 2 runs to compare ({selectedCompareIds.length}/2)
                </Text>
                {selectedCompareIds[0] ? (
                  <Badge label={`Base: ${selectedCompareIds[0]}`} tone="accent" mono />
                ) : null}
                {selectedCompareIds[1] ? (
                  <Badge label={`Target: ${selectedCompareIds[1]}`} tone="success" mono />
                ) : null}
              </View>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <Pressable
                  testID="runs-compare-submit-btn"
                  accessibilityRole="button"
                  disabled={selectedCompareIds.length !== 2}
                  onPress={handleLaunchCompare}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 32,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    opacity: selectedCompareIds.length !== 2 ? 0.45 : pressed ? 0.85 : 1,
                  })}
                >
                  <Icon name="diff" size={12} color={colors.onAccent} />
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Compare ({selectedCompareIds.length}/2)
                  </Text>
                </Pressable>
                <Pressable
                  testID="runs-compare-cancel-btn"
                  accessibilityRole="button"
                  onPress={exitCompareMode}
                  style={({ pressed }) => ({
                    minHeight: 32,
                    paddingHorizontal: spacing.sm + 4,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                    justifyContent: 'center',
                  })}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Cancel
                  </Text>
                </Pressable>
              </View>
            </>
          ) : (
            <>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {filteredRuns.length} run{filteredRuns.length === 1 ? '' : 's'}
              </Text>
              <Pressable
                testID="runs-compare-toggle-btn"
                accessibilityRole="button"
                accessibilityLabel="Compare two runs"
                onPress={() => {
                  selectionHaptic();
                  setCompareMode(true);
                  setSelectedCompareIds([]);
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
                  backgroundColor: pressed ? colors.surfaceRaised : colors.accentSoft,
                })}
              >
                <Icon name="diff" size={13} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Compare
                </Text>
              </Pressable>
            </>
          )}
        </View>
      ) : null}

      {/* Runs List */}
      <BridgeRefreshScrollView
        refreshing={refreshing}
        onRefresh={onRefresh}
        contentContainerStyle={{
          padding: spacing.lg,
          gap: spacing.md,
          paddingBottom: spacing.xxl * 2,
        }}
      >
        {loading && runs.length === 0 ? (
          <View style={{ paddingVertical: spacing.xxl, alignItems: 'center' }}>
            <BridgeLoader framed label="Loading Flow runs…" />
          </View>
        ) : filteredRuns.length === 0 ? (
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
            <Icon name="clock" size={24} color={colors.textMuted} />
            <Text style={[typography.headline, { color: colors.text }]}>
              {runs.length === 0 ? 'No Flow runs yet' : 'No runs match this filter'}
            </Text>
            <Text
              style={[
                typography.subhead,
                { color: colors.textMuted, textAlign: 'center', maxWidth: 320 },
              ]}
            >
              {runs.length === 0
                ? 'Trigger a Dry Run or Run on any Flow to inspect step-by-step traces, mutation plans, and time-travel replays.'
                : 'Switch filter pills above to inspect other execution outcomes.'}
            </Text>
          </View>
        ) : (
          filteredRuns.map((run) => {
            const stMeta = FLOW_STATE_META[run.status] ?? FLOW_STATE_META.queued;
            const isFailed = run.status === 'failed';
            const isWaitingApproval = run.status === 'waiting_approval';
            const isDebuggingThis = debuggingRunId === run.id;
            const isApprovingThis = approvingId === run.id;
            const compareIndex = compareMode ? selectedCompareIds.indexOf(run.id) : -1;
            const isSelectedForCompare = compareIndex >= 0;

            return (
              <Pressable
                key={run.id}
                testID={`flow-run-card-${run.id}`}
                accessibilityRole={compareMode ? 'checkbox' : 'button'}
                accessibilityState={compareMode ? { checked: isSelectedForCompare } : undefined}
                accessibilityLabel={
                  compareMode
                    ? `Select run ${run.flow_name || run.flow_id} (${run.id}) for comparison`
                    : `Inspect run ${run.flow_name || run.flow_id} (${stMeta.label})`
                }
                onPress={() => {
                  if (compareMode) {
                    toggleCompareSelection(run.id);
                  } else {
                    onSelectRun(run);
                  }
                }}
                style={({ pressed }) => ({
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: isSelectedForCompare ? 1.5 : 1,
                  borderColor: isSelectedForCompare
                    ? colors.accent
                    : isFailed
                      ? colors.dangerBorder
                      : isWaitingApproval
                        ? colors.warningBorder
                        : colors.border,
                  backgroundColor: isSelectedForCompare
                    ? colors.accentSoft
                    : pressed
                      ? colors.surfaceRaised
                      : colors.surface,
                  padding: spacing.md + 2,
                  gap: spacing.sm + 2,
                })}
              >
                {/* Top Header Row */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs + 2,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm, flex: 1, minWidth: 160 }}>
                    {compareMode ? (
                      <View
                        style={{
                          width: 22,
                          height: 22,
                          marginTop: 2,
                          borderRadius: 11,
                          borderWidth: 1.5,
                          borderColor: isSelectedForCompare ? colors.accent : colors.border,
                          backgroundColor: isSelectedForCompare ? colors.accent : colors.canvas,
                          alignItems: 'center',
                          justifyContent: 'center',
                          flexShrink: 0,
                        }}
                      >
                        {isSelectedForCompare ? (
                          <Icon name="check" size={12} color={colors.onAccent} />
                        ) : null}
                      </View>
                    ) : null}
                    <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
                      <Text
                        numberOfLines={1}
                        style={[typography.headline, { color: colors.text }]}
                      >
                        {run.flow_name || run.flow_id}
                      </Text>
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                        <Icon name="now" size={12} color={colors.accent} />
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textSecondary, flexShrink: 1 }]}
                        >
                          {run.trigger_summary || run.trigger_event_id || 'Manual trigger'}
                        </Text>
                      </View>
                    </View>
                  </View>

                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: 5,
                    }}
                  >
                    {isSelectedForCompare ? (
                      <Badge
                        label={compareIndex === 0 ? 'Base' : 'Target'}
                        tone={compareIndex === 0 ? 'accent' : 'success'}
                      />
                    ) : null}
                    <Badge
                      label={stMeta.label}
                      tone={stMeta.tone}
                      icon={stateIcon(run.status)}
                    />
                    {run.is_dry_run ? (
                      <Badge label="Dry Run" tone="accent" icon="shield" />
                    ) : null}
                    {run.forked_from_step_id ? (
                      <Badge label={`Fork: ${run.forked_from_step_id}`} tone="muted" mono />
                    ) : null}
                  </View>
                </View>

                {/* Metrics Strip */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: spacing.sm,
                  }}
                >
                  <Text style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
                    {run.id}
                  </Text>
                  <Text style={{ color: colors.border }}>·</Text>
                  <RelativeTime
                    iso={run.started_at}
                    style={[typography.caption, { color: colors.textMuted }]}
                  />
                  <Text style={{ color: colors.border }}>·</Text>
                  <Text
                    style={[
                      typography.mono,
                      typography.tabular,
                      { fontSize: 11.5, color: colors.textSecondary },
                    ]}
                  >
                    {formatDurationMs(run.duration_ms ?? 0)}
                  </Text>
                  <Text style={{ color: colors.border }}>·</Text>
                  <Text
                    style={[
                      typography.mono,
                      typography.tabular,
                      { fontSize: 11.5, color: colors.textMuted },
                    ]}
                  >
                    {formatCost(run.cost_usd, run.total_tokens)}
                  </Text>
                  {run.is_dry_run && Array.isArray(run.mutation_plan) && run.mutation_plan.length > 0 ? (
                    <Badge
                      label={`${run.mutation_plan.length} planned write${run.mutation_plan.length === 1 ? '' : 's'}`}
                      tone="warning"
                    />
                  ) : null}
                </View>

                {/* Failed Step Callout + Prominent "Debug with Agent" CTA */}
                {isFailed ? (
                  <View
                    style={{
                      padding: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                      gap: spacing.sm,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: 6 }}>
                      <Icon name="alert" size={14} color={colors.danger} />
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.danger, fontWeight: '700' },
                          ]}
                        >
                          {run.failed_step_id
                            ? `Failed at step "${run.failed_step_id}"`
                            : 'Execution failed'}
                          {run.error?.code ? ` (${run.error.code})` : ''}
                        </Text>
                        {run.error?.message ? (
                          <Text
                            numberOfLines={2}
                            style={[
                              typography.caption,
                              { color: colors.textSecondary, lineHeight: 17 },
                            ]}
                          >
                            {run.error.message}
                          </Text>
                        ) : null}
                      </View>
                    </View>

                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.xs + 2,
                      }}
                    >
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={
                          run.debug_thread_id
                            ? `Open debug thread for ${run.flow_name || run.flow_id}`
                            : `Debug ${run.flow_name || run.flow_id} with Agent`
                        }
                        disabled={isDebuggingThis}
                        onPress={(e) => {
                          e.stopPropagation?.();
                          selectionHaptic();
                          void onDebugWithAgent(run, run.failed_step_id ?? undefined);
                        }}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 6,
                          minHeight: MIN_TOUCH_TARGET - 8,
                          paddingHorizontal: spacing.md,
                          borderRadius: radius.sm,
                          backgroundColor: colors.accent,
                          opacity: isDebuggingThis ? 0.7 : pressed ? 0.85 : 1,
                        })}
                      >
                        {isDebuggingThis ? (
                          <BridgeLoader size="xs" color={colors.onAccent} />
                        ) : (
                          <Icon name="bug" size={14} color={colors.onAccent} />
                        )}
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.onAccent, fontWeight: '700' },
                          ]}
                        >
                          {isDebuggingThis
                            ? 'Starting Debug Thread…'
                            : run.debug_thread_id
                              ? 'Open Debug Thread'
                              : 'Debug with Agent'}
                        </Text>
                      </Pressable>

                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
                        <Text
                          style={[
                            typography.caption,
                            { color: colors.textSecondary, fontWeight: '600' },
                          ]}
                        >
                          Inspect Replay
                        </Text>
                        <Icon name="chevron-right" size={13} color={colors.textSecondary} />
                      </View>
                    </View>
                  </View>
                ) : null}

                {/* Waiting Approval Inline Actions */}
                {isWaitingApproval ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.sm,
                      padding: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.warningSoft,
                      borderWidth: 1,
                      borderColor: colors.warningBorder,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 160 }}>
                      <Icon name="shield" size={14} color={colors.warning} />
                      <Text
                        style={[
                          typography.caption,
                          { color: colors.warning, fontWeight: '700', flex: 1 },
                        ]}
                      >
                        Paused at human approval gate
                      </Text>
                    </View>
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
                      <Pressable
                        accessibilityRole="button"
                        disabled={isApprovingThis}
                        onPress={(e) => {
                          e.stopPropagation?.();
                          void handleQuickApprove(run.id, false);
                        }}
                        style={({ pressed }) => ({
                          minHeight: 34,
                          paddingHorizontal: spacing.md,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.dangerBorder,
                          backgroundColor: colors.surface,
                          alignItems: 'center',
                          justifyContent: 'center',
                          opacity: isApprovingThis ? 0.5 : pressed ? 0.8 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                          Reject
                        </Text>
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        disabled={isApprovingThis}
                        onPress={(e) => {
                          e.stopPropagation?.();
                          void handleQuickApprove(run.id, true);
                        }}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 5,
                          minHeight: 34,
                          paddingHorizontal: spacing.md,
                          borderRadius: radius.sm,
                          backgroundColor: colors.success,
                          opacity: isApprovingThis ? 0.6 : pressed ? 0.84 : 1,
                        })}
                      >
                        {isApprovingThis ? (
                          <BridgeLoader size="xs" color="#ffffff" />
                        ) : (
                          <Icon name="check" size={13} color="#ffffff" />
                        )}
                        <Text style={[typography.caption, { color: '#ffffff', fontWeight: '700' }]}>
                          Approve
                        </Text>
                      </Pressable>
                    </View>
                  </View>
                ) : null}

                {/* Subtle Inspect Row for healthy/simulated runs */}
                {!isFailed && !isWaitingApproval ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'flex-end',
                      gap: 4,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.accent, fontWeight: '600' },
                      ]}
                    >
                      Open Replay Stepper
                    </Text>
                    <Icon name="chevron-right" size={13} color={colors.accent} />
                  </View>
                ) : null}
              </Pressable>
            );
          })
        )}
      </BridgeRefreshScrollView>
    </View>
  );
}
