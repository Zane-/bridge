import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import {
  FlowCardsCanvas,
  FlowStateGraphCanvas,
} from '@/components/flows/flow-builder-view';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { useTabBarBottomInset } from '@/components/tab-screen-frame';
import {
  FLOW_SIDE_EFFECT_META,
  FLOW_STATE_META,
  formatDurationMs,
} from '@/lib/flows-helpers';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  FlowBlockDefinition,
  FlowRunDetail,
  FlowRunSummary,
  FlowSpec,
  FlowStepEvent,
  FlowStepState,
  FlowValidationIssue,
} from '@/types/flows';

export interface FlowReplayInspectorProps {
  detail: FlowRunDetail;
  blocks: FlowBlockDefinition[];
  isDesktop: boolean;
  busy?: boolean;
  debugging?: boolean;
  breadcrumbs?: { runId: string; label: string }[];
  onSelectBreadcrumb?: (runId: string) => void;
  onInspectChildRun?: (childRunId: string) => void;
  onPinFixture?: (run: FlowRunSummary) => Promise<void> | void;
  pinningFixture?: boolean;
  previousRunId?: string | null;
  onCompareWithRun?: (baseRunId: string, targetRunId: string) => void;
  onBack: () => void;
  onReplayFromStep: (
    fromStepId: string,
    inputOverrides?: Record<string, unknown>,
    dryRun?: boolean,
  ) => Promise<void>;
  onApproveRun: (approved: boolean, note?: string) => Promise<void>;
  onRunLiveNow?: () => Promise<void>;
  onDebugWithAgent: (stepId?: string) => Promise<void>;
  onOpenDebugThread?: (threadId: string) => void;
}

type InspectorTab = 'inputs' | 'outputs' | 'trace';
type InputsDisplayMode = 'resolved' | 'raw';
type CanvasViewMode = 'cards' | 'graph';

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function formatCostShort(tokens?: number | null, costUsd?: number | null): string {
  const safeTok = Number.isFinite(tokens) ? Number(tokens) : 0;
  const safeUsd = Number.isFinite(costUsd) ? Number(costUsd) : 0;
  if (safeTok <= 0 && safeUsd <= 0) return '0 tokens · $0.00';
  const usd = safeUsd > 0 && safeUsd < 0.01 ? '<$0.01' : `$${safeUsd.toFixed(2)}`;
  return `${safeTok} tok · ${usd}`;
}

interface NormalizedTraceEntry {
  ts?: string;
  kind?: string;
  title: string;
  detail?: string;
  is_error?: boolean;
  attempt?: number;
  repaired?: boolean;
  metadata?: Record<string, unknown>;
}

function normalizeTraceEntries(rawTrace: unknown): NormalizedTraceEntry[] {
  if (Array.isArray(rawTrace)) {
    return rawTrace.map((entry, idx) => {
      if (entry && typeof entry === 'object') {
        const rec = entry as Record<string, unknown>;
        const rawDetail = rec.detail;
        const detailObj =
          rawDetail && typeof rawDetail === 'object' && !Array.isArray(rawDetail)
            ? (rawDetail as Record<string, unknown>)
            : undefined;
        const metaObj =
          rec.metadata && typeof rec.metadata === 'object' && !Array.isArray(rec.metadata)
            ? (rec.metadata as Record<string, unknown>)
            : detailObj;
        const isErr = Boolean(rec.is_error || detailObj?.is_error);
        const kindStr = typeof rec.kind === 'string' ? rec.kind : undefined;
        const repairedFlag =
          typeof rec.repaired === 'boolean'
            ? rec.repaired
            : typeof metaObj?.repaired === 'boolean'
              ? metaObj.repaired
              : kindStr?.toLowerCase() === 'schema_retry' && !isErr
                ? true
                : undefined;

        return {
          ts:
            typeof rec.ts === 'string'
              ? rec.ts
              : typeof rec.timestamp === 'string'
                ? rec.timestamp
                : undefined,
          kind: kindStr,
          title:
            typeof rec.title === 'string'
              ? rec.title
              : typeof rec.summary === 'string'
                ? rec.summary
                : typeof rec.event === 'string'
                  ? rec.event
                  : `Trace #${idx + 1}`,
          detail:
            typeof rawDetail === 'string'
              ? rawDetail
              : detailObj
                ? undefined
                : rawDetail !== undefined && rawDetail !== null
                  ? JSON.stringify(rawDetail)
                  : undefined,
          is_error: isErr,
          attempt: typeof rec.attempt === 'number' ? rec.attempt : undefined,
          repaired: repairedFlag,
          metadata: metaObj,
        };
      }
      return { title: `Trace #${idx + 1}`, detail: String(entry) };
    });
  }
  if (rawTrace && typeof rawTrace === 'object') {
    return [
      {
        title: 'Execution Trace',
        detail: JSON.stringify(rawTrace, null, 2),
      },
    ];
  }
  return [];
}

function traceKindMeta(entry: NormalizedTraceEntry): {
  label: string;
  tone: 'accent' | 'success' | 'warning' | 'danger' | 'neutral';
  icon: IconName;
} | null {
  const kind = (entry.kind ?? '').toLowerCase();
  if (kind === 'schema_retry') {
    return entry.repaired
      ? { label: 'Auto-Recovered', tone: 'success', icon: 'check-circle' }
      : { label: 'Schema Retry', tone: 'warning', icon: 'refresh' };
  }
  if (kind === 'schema_validation') {
    return entry.is_error
      ? { label: 'Schema Violation', tone: 'danger', icon: 'alert' }
      : { label: 'Schema Valid', tone: 'success', icon: 'shield' };
  }
  if (kind === 'tool_call') {
    return { label: 'Tool Call', tone: 'accent', icon: 'terminal' };
  }
  if (kind) {
    return {
      label: kind.replace(/_/g, ' '),
      tone: entry.is_error ? 'danger' : 'neutral',
      icon: entry.is_error ? 'alert' : 'info',
    };
  }
  return null;
}

function buildFallbackSpecFromRun(detail: FlowRunDetail): FlowSpec {
  const { run, events } = detail;
  const triggerEvent = events.find((e) => e.step_id === '__trigger__');
  const stepEvents = events.filter((e) => e.step_id !== '__trigger__');
  const uniqueSteps: FlowSpec['steps'] = [];
  const seen = new Set<string>();
  for (const ev of stepEvents) {
    if (seen.has(ev.step_id)) continue;
    seen.add(ev.step_id);
    uniqueSteps.push({
      id: ev.step_id,
      name: ev.step_name || ev.step_id,
      use: ev.block_id,
      with: ev.raw_inputs ?? {},
    });
  }
  return {
    id: run.flow_id,
    name: run.flow_name || run.flow_id,
    description: run.trigger_summary || '',
    enabled: true,
    source: 'user',
    trigger: {
      use: triggerEvent?.block_id || 'manual.run',
      with: triggerEvent?.raw_inputs ?? {},
    },
    steps: uniqueSteps,
  };
}

interface JsonTreeNodeProps {
  value: unknown;
  path: string;
  depth: number;
  collapsedPaths: ReadonlySet<string>;
  onTogglePath: (path: string) => void;
}

function JsonTreeNode({
  value,
  path,
  depth,
  collapsedPaths,
  onTogglePath,
}: JsonTreeNodeProps) {
  const { colors } = useAppTheme();

  if (value === null) {
    return <Text style={[typography.mono, { fontSize: 12, color: colors.warning }]}>null</Text>;
  }
  if (value === undefined) {
    return <Text style={[typography.mono, { fontSize: 12, color: colors.textMuted }]}>undefined</Text>;
  }
  if (typeof value === 'boolean') {
    return (
      <Text style={[typography.mono, { fontSize: 12, color: colors.warning, fontWeight: '600' }]}>
        {String(value)}
      </Text>
    );
  }
  if (typeof value === 'number') {
    return (
      <Text style={[typography.mono, { fontSize: 12, color: colors.accent }]}>{String(value)}</Text>
    );
  }
  if (typeof value === 'string') {
    const isRedacted = value.includes('REDACTED') || value === '***';
    if (isRedacted) {
      return (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: 6,
            paddingVertical: 1,
            borderRadius: 4,
            backgroundColor: colors.successSoft,
            borderWidth: 1,
            borderColor: colors.successBorder,
            alignSelf: 'flex-start',
          }}
        >
          <Icon name="lock" size={10} color={colors.success} />
          <Text style={[typography.mono, { fontSize: 11, color: colors.success }]}>{value}</Text>
        </View>
      );
    }
    return (
      <Text selectable style={[typography.mono, { fontSize: 12, color: colors.success, flexShrink: 1 }]}>
        {JSON.stringify(value)}
      </Text>
    );
  }

  if (Array.isArray(value)) {
    if (value.length === 0) {
      return <Text style={[typography.mono, { fontSize: 12, color: colors.textMuted }]}>[]</Text>;
    }
    const collapsed = collapsedPaths.has(path);
    return (
      <View style={{ gap: 3 }}>
        <Pressable
          accessibilityRole="button"
          onPress={() => onTogglePath(path)}
          style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}
        >
          <Text style={[typography.mono, { fontSize: 11.5, color: colors.accent, fontWeight: '600' }]}>
            {collapsed ? '▸' : '▾'} Array({value.length})
          </Text>
        </Pressable>
        {!collapsed ? (
          <View
            style={{
              paddingLeft: spacing.md,
              borderLeftWidth: 1,
              borderLeftColor: colors.borderSubtle,
              gap: 4,
            }}
          >
            {value.map((item, idx) => (
              <View key={idx} style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 4, alignItems: 'flex-start' }}>
                <Text style={[typography.mono, { fontSize: 11.5, color: colors.textMuted }]}>
                  [{idx}]:
                </Text>
                <View style={{ flex: 1, minWidth: 120 }}>
                  <JsonTreeNode
                    value={item}
                    path={`${path}[${idx}]`}
                    depth={depth + 1}
                    collapsedPaths={collapsedPaths}
                    onTogglePath={onTogglePath}
                  />
                </View>
              </View>
            ))}
          </View>
        ) : null}
      </View>
    );
  }

  if (typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>);
    if (entries.length === 0) {
      return <Text style={[typography.mono, { fontSize: 12, color: colors.textMuted }]}>{'{}'}</Text>;
    }
    const collapsed = depth > 0 && collapsedPaths.has(path);
    if (depth === 0) {
      return (
        <View style={{ gap: 5 }}>
          {entries.map(([k, v]) => (
            <View key={k} style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5, alignItems: 'flex-start' }}>
              <Text style={[typography.mono, { fontSize: 12, color: colors.text, fontWeight: '600' }]}>
                {k}:
              </Text>
              <View style={{ flex: 1, minWidth: 140 }}>
                <JsonTreeNode
                  value={v}
                  path={`${path}.${k}`}
                  depth={depth + 1}
                  collapsedPaths={collapsedPaths}
                  onTogglePath={onTogglePath}
                />
              </View>
            </View>
          ))}
        </View>
      );
    }
    return (
      <View style={{ gap: 3 }}>
        <Pressable
          accessibilityRole="button"
          onPress={() => onTogglePath(path)}
          style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}
        >
          <Text style={[typography.mono, { fontSize: 11.5, color: colors.accent, fontWeight: '600' }]}>
            {collapsed ? '▸' : '▾'} {'{'}
            {entries.length}
            {'}'}
          </Text>
        </Pressable>
        {!collapsed ? (
          <View
            style={{
              paddingLeft: spacing.md,
              borderLeftWidth: 1,
              borderLeftColor: colors.borderSubtle,
              gap: 4,
            }}
          >
            {entries.map(([k, v]) => (
              <View key={k} style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 4, alignItems: 'flex-start' }}>
                <Text style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary, fontWeight: '600' }]}>
                  {k}:
                </Text>
                <View style={{ flex: 1, minWidth: 120 }}>
                  <JsonTreeNode
                    value={v}
                    path={`${path}.${k}`}
                    depth={depth + 1}
                    collapsedPaths={collapsedPaths}
                    onTogglePath={onTogglePath}
                  />
                </View>
              </View>
            ))}
          </View>
        ) : null}
      </View>
    );
  }

  return (
    <Text style={[typography.mono, { fontSize: 12, color: colors.textSecondary }]}>
      {String(value)}
    </Text>
  );
}

export function FlowReplayInspector({
  detail,
  blocks,
  isDesktop,
  busy = false,
  debugging = false,
  breadcrumbs,
  onSelectBreadcrumb,
  onInspectChildRun,
  onPinFixture,
  pinningFixture = false,
  previousRunId = null,
  onCompareWithRun,
  onBack,
  onReplayFromStep,
  onApproveRun,
  onRunLiveNow,
  onDebugWithAgent,
  onOpenDebugThread,
}: FlowReplayInspectorProps) {
  const { colors } = useAppTheme();
  const tabBarInset = useTabBarBottomInset();
  const events = detail.events;
  const run = detail.run;

  const failedIdx = useMemo(
    () => events.findIndex((e) => e.state === 'failed'),
    [events],
  );
  const initialTick = failedIdx >= 0 ? failedIdx : Math.max(0, events.length - 1);

  const [tick, setTick] = useState(initialTick);
  const [playing, setPlaying] = useState(false);
  const [canvasMode, setCanvasMode] = useState<CanvasViewMode>('cards');
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>(
    failedIdx >= 0 ? 'outputs' : 'inputs',
  );
  const [inputsDisplay, setInputsDisplay] = useState<InputsDisplayMode>('resolved');
  const [collapsedPaths, setCollapsedPaths] = useState<Set<string>>(() => new Set());

  // Approval Gate Note
  const [approvalNote, setApprovalNote] = useState('');
  const [approving, setApproving] = useState(false);

  // Edit Input & Re-run Modal
  const [editModalOpen, setEditModalOpen] = useState(false);
  const [overrideText, setOverrideText] = useState('{}');
  const [overrideDryRun, setOverrideDryRun] = useState(run.is_dry_run);
  const [overrideError, setOverrideError] = useState<string | null>(null);

  // Re-initialize tick when switching runs
  useEffect(() => {
    const nextFailed = detail.events.findIndex((e) => e.state === 'failed');
    setTick(nextFailed >= 0 ? nextFailed : Math.max(0, detail.events.length - 1));
    setPlaying(false);
    setInspectorTab(nextFailed >= 0 ? 'outputs' : 'inputs');
    setOverrideDryRun(detail.run.is_dry_run);
  }, [detail.run.id, detail.events.length]);

  const maxTick = Math.max(0, events.length - 1);
  const clampedTick = Math.min(Math.max(0, tick), maxTick);
  const currentEvent: FlowStepEvent | null = events[clampedTick] ?? null;

  // Auto-advance when Play is active
  useEffect(() => {
    if (!playing || events.length <= 1) return;
    const timer = setInterval(() => {
      setTick((prev) => {
        if (prev >= maxTick) {
          setPlaying(false);
          return maxTick;
        }
        return prev + 1;
      });
    }, 900);
    return () => clearInterval(timer);
  }, [events.length, maxTick, playing]);

  const blocksById = useMemo(() => {
    const map = new Map<string, FlowBlockDefinition>();
    for (const b of blocks) map.set(b.id, b);
    return map;
  }, [blocks]);

  const flowSpec = useMemo<FlowSpec>(
    () => detail.flow?.spec ?? buildFallbackSpecFromRun(detail),
    [detail],
  );

  const emptyIssues = useMemo(() => new Map<string, FlowValidationIssue[]>(), []);

  // Compute step states at scrubbed tick T
  const stepStatesAtTick = useMemo(() => {
    const map: Record<string, FlowStepState> = {};
    events.forEach((ev, idx) => {
      if (idx < clampedTick) {
        map[ev.step_id] = ev.state;
      } else if (idx === clampedTick) {
        map[ev.step_id] =
          ev.state === 'failed'
            ? 'failed'
            : ev.state === 'skipped'
              ? 'skipped'
              : ev.state === 'waiting_approval'
                ? 'waiting_approval'
                : ev.state === 'simulated'
                  ? 'simulated'
                  : 'running';
      } else if (!(ev.step_id in map)) {
        map[ev.step_id] = 'queued';
      }
    });
    return map;
  }, [clampedTick, events]);

  const isFailedRun = run.status === 'failed' || failedIdx >= 0;
  const targetDebugStepId =
    currentEvent?.state === 'failed'
      ? currentEvent.step_id
      : run.failed_step_id ?? (failedIdx >= 0 ? events[failedIdx]?.step_id : undefined);

  const handleDebugCta = useCallback(() => {
    selectionHaptic();
    if (run.debug_thread_id && onOpenDebugThread) {
      onOpenDebugThread(run.debug_thread_id);
      return;
    }
    void onDebugWithAgent(targetDebugStepId);
  }, [onDebugWithAgent, onOpenDebugThread, run.debug_thread_id, targetDebugStepId]);

  const handleSelectCanvasStep = useCallback(
    (stepId: string) => {
      const idx = events.findIndex((e) => e.step_id === stepId);
      if (idx >= 0) {
        selectionHaptic();
        setPlaying(false);
        setTick(idx);
      }
    },
    [events],
  );

  const handleToggleJsonPath = useCallback((path: string) => {
    setCollapsedPaths((prev) => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  }, []);

  const openEditOverrideModal = useCallback(() => {
    if (!currentEvent) return;
    selectionHaptic();
    setOverrideText(JSON.stringify(currentEvent.resolved_inputs ?? {}, null, 2));
    setOverrideDryRun(run.is_dry_run);
    setOverrideError(null);
    setEditModalOpen(true);
  }, [currentEvent, run.is_dry_run]);

  const handleSubmitOverrideReplay = useCallback(async () => {
    if (!currentEvent) return;
    try {
      const parsed = JSON.parse(overrideText.trim() || '{}');
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        setOverrideError('Input overrides must be a JSON object.');
        return;
      }
      setOverrideError(null);
      setEditModalOpen(false);
      await onReplayFromStep(
        currentEvent.step_id,
        parsed as Record<string, unknown>,
        overrideDryRun,
      );
    } catch (err) {
      setOverrideError(err instanceof Error ? err.message : 'Invalid JSON');
    }
  }, [currentEvent, onReplayFromStep, overrideDryRun, overrideText]);

  const handleApprovalDecision = useCallback(
    async (approved: boolean) => {
      if (approving || busy) return;
      selectionHaptic();
      setApproving(true);
      try {
        await onApproveRun(approved, approvalNote.trim() || undefined);
        setApprovalNote('');
      } finally {
        setApproving(false);
      }
    },
    [approvalNote, approving, busy, onApproveRun],
  );

  const runStateMeta = FLOW_STATE_META[run.status] ?? FLOW_STATE_META.queued;
  const replayedFromRunId =
    run.replayed_from_run_id ||
    (typeof run.trigger_payload?.__replayed_from_run_id === 'string'
      ? run.trigger_payload.__replayed_from_run_id
      : null);
  const replayedEventAt =
    run.replayed_event_at ||
    (typeof run.trigger_payload?.__replayed_event_at === 'string'
      ? run.trigger_payload.__replayed_event_at
      : null);
  const isReplayedRealEvent = Boolean(replayedFromRunId || replayedEventAt);

  const renderDebugButton = (compactBtn = false) => (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={run.debug_thread_id ? 'Open Debug Thread' : 'Debug with Agent'}
      disabled={debugging}
      onPress={handleDebugCta}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: 6,
        minHeight: compactBtn ? 32 : 36,
        paddingHorizontal: compactBtn ? spacing.sm + 4 : spacing.md,
        borderRadius: radius.sm,
        backgroundColor: colors.accent,
        opacity: debugging ? 0.65 : pressed ? 0.85 : 1,
      })}
    >
      {debugging ? (
        <BridgeLoader size="xs" color={colors.onAccent} />
      ) : (
        <Icon name="bug" size={14} color={colors.onAccent} />
      )}
      <Text
        style={[
          typography.caption,
          { color: colors.onAccent, fontWeight: '700', fontSize: compactBtn ? 11.5 : 12.5 },
        ]}
      >
        {debugging
          ? 'Opening Debug Thread…'
          : run.debug_thread_id
            ? 'Open Debug Thread'
            : 'Debug with Agent'}
      </Text>
    </Pressable>
  );

  const renderMutationPlanPanel = () => {
    if (!run.is_dry_run) return null;
    const executedCount = events.filter((e) => e.state === 'succeeded').length;
    const skippedCount = events.filter((e) => e.state === 'skipped').length;
    const planItems = Array.isArray(run.mutation_plan) ? run.mutation_plan : [];

    return (
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: colors.accentBorder,
          backgroundColor: colors.surface,
          gap: spacing.sm + 2,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs + 2,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 160 }}>
            <Icon name="shield" size={16} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
              Dry-Run Mutation Plan
            </Text>
          </View>
          {onRunLiveNow ? (
            <Pressable
              accessibilityRole="button"
              disabled={busy}
              onPress={() => void onRunLiveNow()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 32,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: busy ? 0.55 : pressed ? 0.84 : 1,
              })}
            >
              <Icon name="play" size={12} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Run Live Now
              </Text>
            </Pressable>
          ) : null}
        </View>

        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
          <Badge label={`${executedCount} read-only executed`} tone="success" icon="check" />
          <Badge
            label={`${planItems.length} write${planItems.length === 1 ? '' : 's'} intercepted (0 sent)`}
            tone="warning"
            icon="shield"
          />
          {skippedCount > 0 ? <Badge label={`${skippedCount} skipped`} tone="muted" /> : null}
          {isReplayedRealEvent ? (
            <Badge label="Replayed real event" tone="accent" icon="refresh" />
          ) : null}
        </View>

        {isReplayedRealEvent ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 6,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
            }}
          >
            <Icon name="refresh" size={12} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              Replayed real event
            </Text>
            {replayedFromRunId ? (
              <Text style={[typography.mono, { fontSize: 11, color: colors.textSecondary }]}>
                from {replayedFromRunId}
              </Text>
            ) : null}
            {replayedEventAt ? (
              <RelativeTime
                iso={replayedEventAt}
                prefix="· captured "
                style={[typography.caption, { fontSize: 11, color: colors.textMuted }]}
              />
            ) : null}
          </View>
        ) : null}

        {planItems.length === 0 ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            No write or external mutations were planned on this execution path.
          </Text>
        ) : (
          <View style={{ gap: spacing.xs + 2 }}>
            {planItems.map((item, idx) => {
              const seMeta = FLOW_SIDE_EFFECT_META[item.side_effects] ?? FLOW_SIDE_EFFECT_META.external_write;
              const blockOrActionId =
                item.block_id ||
                (item as unknown as { action_id?: string }).action_id ||
                'action';
              return (
                <View
                  key={`${item.step_id}-${idx}`}
                  style={{
                    padding: spacing.sm + 2,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.warningBorder,
                    backgroundColor: colors.warningSoft,
                    gap: 4,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: 5,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                      {item.step_name || item.step_id}{' '}
                      <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                        ({blockOrActionId})
                      </Text>
                    </Text>
                    <View style={{ flexDirection: 'row', gap: 4, flexWrap: 'wrap' }}>
                      <Badge label={seMeta.label} tone={seMeta.tone} />
                      <Badge label={item.dry_run_mode} tone="muted" mono />
                    </View>
                  </View>
                  {item.target ? (
                    <Text style={[typography.mono, { fontSize: 11, color: colors.accent }]}>
                      target: {item.target}
                    </Text>
                  ) : null}
                  <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                    {item.summary}
                  </Text>
                </View>
              );
            })}
          </View>
        )}
      </View>
    );
  };

  const renderApprovalGateCard = () => {
    if (run.status !== 'waiting_approval') return null;
    return (
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: colors.warningBorder,
          backgroundColor: colors.warningSoft,
          gap: spacing.sm + 2,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Icon name="shield" size={16} color={colors.warning} />
          <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
            Human Approval Gate Waiting
          </Text>
        </View>
        <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
          This run paused at a <Text style={typography.mono}>logic.approval_gate</Text> step.
          Approve to resume downstream steps live, or reject to halt/branch.
        </Text>
        <BridgeTextInput
          value={approvalNote}
          onChangeText={setApprovalNote}
          placeholder="Optional decision note…"
          placeholderTextColor={colors.textMuted}
          editable={!approving && !busy}
          style={{
            minHeight: 38,
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.xs + 2,
            borderRadius: radius.sm,
            borderWidth: 1,
            borderColor: colors.border,
            backgroundColor: colors.surface,
            color: colors.text,
            fontSize: 13,
          }}
        />
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
          <Pressable
            accessibilityRole="button"
            disabled={approving || busy}
            onPress={() => void handleApprovalDecision(true)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              backgroundColor: colors.success,
              opacity: approving || busy ? 0.6 : pressed ? 0.85 : 1,
            })}
          >
            {approving ? (
              <BridgeLoader size="xs" color="#ffffff" />
            ) : (
              <Icon name="check-circle" size={14} color="#ffffff" />
            )}
            <Text style={[typography.caption, { color: '#ffffff', fontWeight: '700' }]}>
              Approve &amp; Resume
            </Text>
          </Pressable>
          <Pressable
            accessibilityRole="button"
            disabled={approving || busy}
            onPress={() => void handleApprovalDecision(false)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
              backgroundColor: colors.surface,
              opacity: approving || busy ? 0.6 : pressed ? 0.85 : 1,
            })}
          >
            <Icon name="x-circle" size={14} color={colors.danger} />
            <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
              Reject
            </Text>
          </Pressable>
        </View>
      </View>
    );
  };

  const renderValueInspector = () => {
    if (!currentEvent) {
      return (
        <View style={{ padding: spacing.lg, alignItems: 'center', gap: spacing.xs }}>
          <Text style={[typography.headline, { color: colors.text }]}>No Step Events Recorded</Text>
          <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
            This run has not emitted step trace events yet.
          </Text>
        </View>
      );
    }

    const stMeta = FLOW_STATE_META[currentEvent.state] ?? FLOW_STATE_META.queued;
    const isStepFailed = currentEvent.state === 'failed' || Boolean(currentEvent.error);
    const redactedSecrets = Array.isArray(currentEvent.redacted_secrets)
      ? currentEvent.redacted_secrets
      : [];
    const traceEntries = normalizeTraceEntries(currentEvent.trace);
    const hasSchemaAutoRecovery = traceEntries.some(
      (entry) => (entry.kind ?? '').toLowerCase() === 'schema_retry' && entry.repaired,
    );
    const isStepStreaming = run.status === 'running' || currentEvent.state === 'running';
    const childRunId =
      currentEvent.child_run_id ||
      (currentEvent.output &&
      typeof currentEvent.output === 'object' &&
      !Array.isArray(currentEvent.output) &&
      typeof (currentEvent.output as Record<string, unknown>).child_run_id === 'string'
        ? String((currentEvent.output as Record<string, unknown>).child_run_id)
        : null);
    const childRunSummary = childRunId
      ? detail.child_runs?.find((cr) => cr.id === childRunId) ?? null
      : null;
    const childRunMeta = childRunSummary
      ? FLOW_STATE_META[childRunSummary.status] ?? FLOW_STATE_META.queued
      : null;

    return (
      <View style={{ gap: spacing.md }}>
        {/* Step Metadata */}
        <View style={{ gap: 6 }}>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 5 }}>
            <Badge label={stMeta.label} tone={stMeta.tone} />
            {hasSchemaAutoRecovery ? (
              <Badge label="Schema Auto-Repaired" tone="success" icon="refresh" />
            ) : null}
            <Text style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
              {currentEvent.block_id}
            </Text>
          </View>
          <Text style={[typography.headline, { color: colors.text }]}>
            {currentEvent.step_name || currentEvent.step_id}
          </Text>
          <Text
            style={[
              typography.mono,
              typography.tabular,
              { fontSize: 11.5, color: colors.textMuted },
            ]}
          >
            Step {clampedTick + 1}/{events.length} · attempt {currentEvent.attempt || 1} ·{' '}
            {formatDurationMs(currentEvent.duration_ms ?? 0)} ·{' '}
            {formatCostShort(currentEvent.tokens_used, currentEvent.cost_usd)}
          </Text>
        </View>

        {/* Nested Sub-Flow Drill-Down Card (logic.call_flow with child_run_id) */}
        {childRunId ? (
          <View
            testID="replay-subflow-drill-card"
            style={{
              padding: spacing.sm + 4,
              borderRadius: radius.md,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              backgroundColor: colors.accentSoft,
              gap: spacing.sm,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: 6,
              }}
            >
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 8,
                  flex: 1,
                  minWidth: 0,
                }}
              >
                <View
                  style={{
                    width: 28,
                    height: 28,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    alignItems: 'center',
                    justifyContent: 'center',
                    flexShrink: 0,
                  }}
                >
                  <Icon name="layers" size={14} color={colors.accent} />
                </View>
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text
                    numberOfLines={1}
                    style={[typography.caption, { color: colors.text, fontWeight: '700', fontSize: 13 }]}
                  >
                    {childRunSummary?.flow_name ||
                      (typeof currentEvent.resolved_inputs?.flow_id === 'string'
                        ? currentEvent.resolved_inputs.flow_id
                        : 'Nested Sub-Flow')}
                  </Text>
                  <Text numberOfLines={1} style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
                    {childRunId}
                    {childRunSummary ? ` · ${formatDurationMs(childRunSummary.duration_ms ?? 0)}` : ''}
                  </Text>
                </View>
              </View>
              {childRunMeta ? <Badge label={childRunMeta.label} tone={childRunMeta.tone} /> : null}
            </View>

            {onInspectChildRun ? (
              <Pressable
                testID="replay-drill-subflow-btn"
                accessibilityRole="button"
                accessibilityLabel="Drill Into Sub-Flow"
                onPress={() => {
                  selectionHaptic();
                  onInspectChildRun(childRunId);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: 6,
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: pressed ? 0.85 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Drill Into Sub-Flow →
                </Text>
              </Pressable>
            ) : null}
          </View>
        ) : null}

        {/* Secrets Redacted Badge */}
        {redactedSecrets.length > 0 ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.successBorder,
              backgroundColor: colors.successSoft,
            }}
          >
            <Icon name="lock" size={13} color={colors.success} />
            <Text style={[typography.caption, { color: colors.success, flex: 1, fontSize: 11.5 }]}>
              <Text style={{ fontWeight: '700' }}>
                Secrets Redacted ({redactedSecrets.length}):{' '}
              </Text>
              <Text style={typography.mono}>{redactedSecrets.join(', ')}</Text>
            </Text>
          </View>
        ) : null}

        {/* Inspector Tabs: Inputs | Outputs | Trace */}
        <View
          accessibilityRole="tablist"
          style={{
            flexDirection: 'row',
            backgroundColor: colors.canvas,
            borderRadius: radius.sm + 2,
            borderWidth: 1,
            borderColor: colors.border,
            padding: 3,
            gap: 3,
          }}
        >
          {(
            [
              { key: 'inputs', label: 'Inputs' },
              { key: 'outputs', label: 'Outputs' },
              { key: 'trace', label: `Trace (${traceEntries.length})` },
            ] as const
          ).map((t) => {
            const active = inspectorTab === t.key;
            return (
              <Pressable
                key={t.key}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                onPress={() => {
                  selectionHaptic();
                  setInspectorTab(t.key);
                }}
                style={{
                  flex: 1,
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
                  {t.label}
                </Text>
              </Pressable>
            );
          })}
        </View>

        {/* Tab Body */}
        {inspectorTab === 'inputs' ? (
          <View style={{ gap: spacing.sm }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.xs,
              }}
            >
              <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11 }]}>
                Step Inputs
              </Text>
              <View
                accessibilityRole="tablist"
                style={{
                  flexDirection: 'row',
                  backgroundColor: colors.canvas,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: 2,
                  gap: 2,
                }}
              >
                {(
                  [
                    { key: 'resolved', label: 'Resolved' },
                    { key: 'raw', label: 'Raw {{expr}}' },
                  ] as const
                ).map((modeOpt) => {
                  const active = inputsDisplay === modeOpt.key;
                  return (
                    <Pressable
                      key={modeOpt.key}
                      accessibilityRole="tab"
                      accessibilityState={{ selected: active }}
                      onPress={() => {
                        selectionHaptic();
                        setInputsDisplay(modeOpt.key);
                      }}
                      style={{
                        paddingHorizontal: 8,
                        paddingVertical: 4,
                        borderRadius: radius.xs,
                        backgroundColor: active ? colors.accentSoft : 'transparent',
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : 'transparent',
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            fontSize: 11,
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {modeOpt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            <View
              style={{
                padding: spacing.sm + 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.codeBg,
              }}
            >
              <JsonTreeNode
                value={
                  inputsDisplay === 'raw'
                    ? (currentEvent.raw_inputs ?? {})
                    : (currentEvent.resolved_inputs ?? {})
                }
                path={`in_${currentEvent.step_id}_${inputsDisplay}`}
                depth={0}
                collapsedPaths={collapsedPaths}
                onTogglePath={handleToggleJsonPath}
              />
            </View>
          </View>
        ) : inspectorTab === 'outputs' ? (
          <View style={{ gap: spacing.sm }}>
            {/* Error Callout + Prominent "Debug with Agent" CTA */}
            {isStepFailed ? (
              <View
                style={{
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  backgroundColor: colors.dangerSoft,
                  gap: spacing.sm,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: 6 }}>
                  <Icon name="alert" size={15} color={colors.danger} />
                  <View style={{ flex: 1, gap: 3 }}>
                    <Text style={[typography.mono, { color: colors.danger, fontWeight: '700', fontSize: 12 }]}>
                      {currentEvent.error?.code || 'STEP_FAILED'}
                    </Text>
                    <Text style={[typography.caption, { color: colors.text, lineHeight: 18 }]}>
                      {currentEvent.error?.message || run.error?.message || 'Step failed during execution.'}
                    </Text>
                    {currentEvent.error?.hint ? (
                      <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                        Hint: {currentEvent.error.hint}
                      </Text>
                    ) : null}
                  </View>
                </View>

                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs + 2 }}>
                  {renderDebugButton(false)}
                </View>
              </View>
            ) : null}

            <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11 }]}>
              Typed Outputs
            </Text>
            <View
              style={{
                padding: spacing.sm + 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.codeBg,
              }}
            >
              <JsonTreeNode
                value={currentEvent.output ?? {}}
                path={`out_${currentEvent.step_id}`}
                depth={0}
                collapsedPaths={collapsedPaths}
                onTogglePath={handleToggleJsonPath}
              />
            </View>
          </View>
        ) : (
          <View style={{ gap: spacing.xs + 2 }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.xs,
              }}
            >
              <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11 }]}>
                Execution Trace
              </Text>
              {isStepStreaming ? (
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                  <BridgeLoader size="xs" tone="accent" />
                  <Text style={[typography.caption, { color: colors.accent, fontSize: 11, fontWeight: '700' }]}>
                    Live streaming
                  </Text>
                </View>
              ) : null}
            </View>
            {traceEntries.length === 0 ? (
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {isStepStreaming
                  ? 'Waiting for streamed step trace events…'
                  : 'No trace entries recorded for this step.'}
              </Text>
            ) : (
              traceEntries.map((entry, idx) => {
                const kindMeta = traceKindMeta(entry);
                const isSchemaRetry = (entry.kind ?? '').toLowerCase() === 'schema_retry';
                const borderColor = entry.is_error
                  ? colors.dangerBorder
                  : isSchemaRetry && entry.repaired
                    ? colors.successBorder
                    : isSchemaRetry
                      ? colors.warningBorder
                      : colors.borderSubtle;
                const bgColor = entry.is_error
                  ? colors.dangerSoft
                  : isSchemaRetry && entry.repaired
                    ? colors.successSoft
                    : isSchemaRetry
                      ? colors.warningSoft
                      : colors.surfaceMuted;

                return (
                  <View
                    key={idx}
                    style={{
                      padding: spacing.sm + 2,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor,
                      backgroundColor: bgColor,
                      gap: 5,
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
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: 5,
                          flex: 1,
                          minWidth: 120,
                        }}
                      >
                        {kindMeta ? (
                          <Badge
                            label={kindMeta.label}
                            tone={kindMeta.tone}
                            icon={kindMeta.icon}
                          />
                        ) : null}
                        {entry.attempt !== undefined ? (
                          <Badge label={`Attempt ${entry.attempt}`} tone="muted" mono />
                        ) : null}
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: entry.is_error ? colors.danger : colors.text,
                              fontWeight: '700',
                              flexShrink: 1,
                            },
                          ]}
                        >
                          {entry.title}
                        </Text>
                      </View>
                      {entry.ts ? (
                        <Text style={[typography.mono, { fontSize: 10, color: colors.textMuted }]}>
                          {entry.ts}
                        </Text>
                      ) : null}
                    </View>
                    {entry.detail ? (
                      <Text
                        selectable
                        style={[
                          typography.mono,
                          { fontSize: 11.5, color: colors.textSecondary, lineHeight: 17 },
                        ]}
                      >
                        {entry.detail}
                      </Text>
                    ) : null}
                    {entry.metadata && Object.keys(entry.metadata).length > 0 ? (
                      <View
                        style={{
                          padding: spacing.xs + 2,
                          borderRadius: radius.xs,
                          backgroundColor: colors.codeBg,
                          borderWidth: 1,
                          borderColor: colors.borderSubtle,
                        }}
                      >
                        <JsonTreeNode
                          value={entry.metadata}
                          path={`trace_meta_${currentEvent.step_id}_${idx}`}
                          depth={0}
                          collapsedPaths={collapsedPaths}
                          onTogglePath={handleToggleJsonPath}
                        />
                      </View>
                    ) : null}
                  </View>
                );
              })
            )}
          </View>
        )}

        {/* Footer Recovery Actions */}
        <View
          style={{
            flexDirection: 'row',
            flexWrap: 'wrap',
            gap: spacing.xs + 2,
            paddingTop: spacing.md,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          <Pressable
            accessibilityRole="button"
            disabled={busy}
            onPress={() => {
              selectionHaptic();
              void onReplayFromStep(currentEvent.step_id, undefined, run.is_dry_run);
            }}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              backgroundColor: colors.accentSoft,
              opacity: busy ? 0.5 : pressed ? 0.82 : 1,
            })}
          >
            <Icon name="refresh" size={13} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              Replay from Here
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            disabled={busy}
            onPress={openEditOverrideModal}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
              opacity: busy ? 0.5 : 1,
            })}
          >
            <Icon name="edit" size={13} color={colors.text} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
              Edit Input &amp; Re-run
            </Text>
          </Pressable>
        </View>
      </View>
    );
  };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Replay Header + Transport Stepper Bar */}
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
        {/* Nested Sub-Flow Breadcrumb Trail (Parent Flow > Sub-Flow) */}
        {breadcrumbs && breadcrumbs.length > 1 ? (
          <ScrollView
            testID="replay-subflow-breadcrumbs"
            horizontal
            showsHorizontalScrollIndicator={false}
            contentContainerStyle={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
            }}
          >
            <Icon name="layers" size={12} color={colors.accent} />
            {breadcrumbs.map((crumb, idx) => {
              const isLast = idx === breadcrumbs.length - 1;
              return (
                <React.Fragment key={`${crumb.runId}-${idx}`}>
                  {idx > 0 ? (
                    <Icon name="chevron-right" size={11} color={colors.textMuted} />
                  ) : null}
                  {isLast || !onSelectBreadcrumb ? (
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.caption,
                        { color: colors.text, fontWeight: '700', fontSize: 12 },
                      ]}
                    >
                      {crumb.label}
                    </Text>
                  ) : (
                    <Pressable
                      testID={`replay-breadcrumb-${crumb.runId}`}
                      accessibilityRole="button"
                      accessibilityLabel={`Return to ${crumb.label}`}
                      onPress={() => {
                        selectionHaptic();
                        onSelectBreadcrumb(crumb.runId);
                      }}
                      style={({ pressed }) => ({
                        paddingHorizontal: 7,
                        paddingVertical: 3,
                        borderRadius: radius.xs,
                        backgroundColor: pressed ? colors.surfaceRaised : colors.accentSoft,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                      })}
                    >
                      <Text
                        numberOfLines={1}
                        style={[
                          typography.caption,
                          { color: colors.accent, fontWeight: '700', fontSize: 11.5 },
                        ]}
                      >
                        {crumb.label}
                      </Text>
                    </Pressable>
                  )}
                </React.Fragment>
              );
            })}
          </ScrollView>
        ) : null}

        {/* Row 1: Back + Flow Name + Status + Debug with Agent + Pin/Compare + Cards/Graph Toggle */}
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
              gap: spacing.xs + 2,
              flex: 1,
              minWidth: 180,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Back to Runs"
              onPress={onBack}
              style={({ pressed }) => ({
                width: 34,
                height: 34,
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

            <Text numberOfLines={1} style={[typography.headline, { color: colors.text, flexShrink: 1 }]}>
              {run.flow_name || flowSpec.name || run.flow_id}
            </Text>
            <Badge label={runStateMeta.label} tone={runStateMeta.tone} />
            {run.is_dry_run ? <Badge label="Dry Run" tone="accent" icon="shield" /> : null}
            {isReplayedRealEvent ? (
              <Badge label="Replayed real event" tone="accent" icon="refresh" />
            ) : null}
            <Text style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
              {run.id}
            </Text>
          </View>

          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs + 2 }}>
            {!run.is_dry_run && onPinFixture ? (
              <Pressable
                testID="replay-pin-fixture-btn"
                accessibilityRole="button"
                accessibilityLabel="Pin as Test Fixture"
                disabled={pinningFixture || busy}
                onPress={() => {
                  selectionHaptic();
                  void onPinFixture(run);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 32,
                  paddingHorizontal: spacing.sm + 3,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  backgroundColor: colors.accentSoft,
                  opacity: pinningFixture || busy ? 0.55 : pressed ? 0.82 : 1,
                })}
              >
                {pinningFixture ? (
                  <BridgeLoader size="xs" color={colors.accent} />
                ) : (
                  <Icon name="pin" size={12} color={colors.accent} />
                )}
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11.5 }]}>
                  {pinningFixture ? 'Pinning…' : 'Pin Fixture'}
                </Text>
              </Pressable>
            ) : null}

            {previousRunId && onCompareWithRun && previousRunId !== run.id ? (
              <Pressable
                testID="replay-compare-btn"
                accessibilityRole="button"
                accessibilityLabel="Compare with previous run"
                disabled={busy}
                onPress={() => {
                  selectionHaptic();
                  onCompareWithRun(previousRunId, run.id);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 32,
                  paddingHorizontal: spacing.sm + 3,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                  opacity: busy ? 0.55 : 1,
                })}
              >
                <Icon name="diff" size={12} color={colors.textSecondary} />
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700', fontSize: 11.5 }]}>
                  Compare
                </Text>
              </Pressable>
            ) : null}

            {isFailedRun ? renderDebugButton(true) : null}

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
              {(['cards', 'graph'] as const).map((m) => {
                const active = canvasMode === m;
                return (
                  <Pressable
                    key={m}
                    accessibilityRole="tab"
                    accessibilityState={{ selected: active }}
                    onPress={() => {
                      selectionHaptic();
                      setCanvasMode(m);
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
                      {m === 'cards' ? 'Cards' : 'Graph'}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          </View>
        </View>

        {/* Row 2: Replay Stepper Controls & Scrub Track */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: spacing.xs + 2,
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Previous step"
            disabled={clampedTick <= 0}
            onPress={() => {
              selectionHaptic();
              setPlaying(false);
              setTick((t) => Math.max(0, t - 1));
            }}
            style={({ pressed }) => ({
              width: 34,
              height: 34,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
              alignItems: 'center',
              justifyContent: 'center',
              opacity: clampedTick <= 0 ? 0.35 : 1,
            })}
          >
            <Icon name="chevron-left" size={14} color={colors.text} />
          </Pressable>

          <Pressable
            accessibilityRole="button"
            accessibilityLabel={playing ? 'Pause replay' : 'Play replay'}
            disabled={events.length <= 1}
            onPress={() => {
              selectionHaptic();
              if (!playing && clampedTick >= maxTick) {
                setTick(0);
              }
              setPlaying((p) => !p);
            }}
            style={({ pressed }) => ({
              width: 34,
              height: 34,
              borderRadius: radius.sm,
              backgroundColor: colors.accent,
              alignItems: 'center',
              justifyContent: 'center',
              opacity: events.length <= 1 ? 0.4 : pressed ? 0.85 : 1,
            })}
          >
            <Icon name={playing ? 'pause' : 'play'} size={13} color={colors.onAccent} />
          </Pressable>

          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Next step"
            disabled={clampedTick >= maxTick}
            onPress={() => {
              selectionHaptic();
              setPlaying(false);
              setTick((t) => Math.min(maxTick, t + 1));
            }}
            style={({ pressed }) => ({
              width: 34,
              height: 34,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
              alignItems: 'center',
              justifyContent: 'center',
              opacity: clampedTick >= maxTick ? 0.35 : 1,
            })}
          >
            <Icon name="chevron-right" size={14} color={colors.text} />
          </Pressable>

          {/* Interactive Step Scrub Track */}
          <View
            style={{
              flex: 1,
              minWidth: 140,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: 6,
              paddingVertical: 6,
              borderRadius: radius.full,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.canvas,
            }}
          >
            {events.map((ev, idx) => {
              const isCurrent = idx === clampedTick;
              const isPast = idx < clampedTick;
              const dotColor =
                ev.state === 'failed'
                  ? colors.danger
                  : ev.state === 'waiting_approval'
                    ? colors.warning
                    : ev.state === 'simulated'
                      ? colors.accent
                      : ev.state === 'skipped'
                        ? colors.textMuted
                        : colors.success;
              return (
                <Pressable
                  key={`${ev.id}-${idx}`}
                  accessibilityRole="button"
                  accessibilityLabel={`Jump to step ${idx + 1}: ${ev.step_name || ev.step_id}`}
                  onPress={() => {
                    selectionHaptic();
                    setPlaying(false);
                    setTick(idx);
                  }}
                  style={{
                    flex: 1,
                    height: isCurrent ? 14 : 10,
                    borderRadius: radius.full,
                    backgroundColor: isCurrent || isPast ? dotColor : colors.border,
                    opacity: isCurrent ? 1 : isPast ? 0.72 : 0.45,
                    borderWidth: isCurrent ? 2 : 0,
                    borderColor: colors.text,
                  }}
                />
              );
            })}
          </View>

          <Text
            style={[
              typography.mono,
              typography.tabular,
              { fontSize: 12, color: colors.textSecondary, fontWeight: '600' },
            ]}
          >
            Step {events.length > 0 ? clampedTick + 1 : 0} / {events.length}
          </Text>

          {failedIdx >= 0 ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Jump to Error step"
              onPress={() => {
                selectionHaptic();
                setPlaying(false);
                setTick(failedIdx);
                setInspectorTab('outputs');
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 32,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                backgroundColor: colors.dangerSoft,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Icon name="alert" size={12} color={colors.danger} />
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '700', fontSize: 11.5 }]}>
                Jump to Error
              </Text>
            </Pressable>
          ) : null}
        </View>
      </View>

      {/* Main Split Workspace: Canvas + Value Inspector */}
      <View style={{ flex: 1, flexDirection: isDesktop ? 'row' : 'column' }}>
        <ScrollView
          style={{ flex: 1 }}
          scrollIndicatorInsets={{ bottom: isDesktop ? 0 : tabBarInset }}
          contentContainerStyle={{
            padding: spacing.lg,
            gap: spacing.md,
            paddingBottom: isDesktop ? spacing.xxl : Math.max(spacing.xxl * 2, tabBarInset + 24),
          }}
        >
          {renderApprovalGateCard()}
          {renderMutationPlanPanel()}

          {/* Mobile Inline Value Inspector Card */}
          {!isDesktop ? (
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor:
                  currentEvent?.state === 'failed' ? colors.dangerBorder : colors.accentBorder,
                backgroundColor: colors.surface,
              }}
            >
              {renderValueInspector()}
            </View>
          ) : null}

          {canvasMode === 'cards' ? (
            <FlowCardsCanvas
              spec={flowSpec}
              blocksById={blocksById}
              issuesByStep={emptyIssues}
              selectedStepId={currentEvent?.step_id ?? null}
              stepStates={stepStatesAtTick}
              isReadOnly
              onSelectStep={handleSelectCanvasStep}
            />
          ) : (
            <FlowStateGraphCanvas
              spec={flowSpec}
              blocksById={blocksById}
              issuesByStep={emptyIssues}
              selectedStepId={currentEvent?.step_id ?? null}
              stepStates={stepStatesAtTick}
              compact={!isDesktop}
              onSelectStep={handleSelectCanvasStep}
            />
          )}
        </ScrollView>

        {/* Desktop Right Value Inspector Dock */}
        {isDesktop ? (
          <View
            style={{
              width: 424,
              borderLeftWidth: 1,
              borderLeftColor: colors.border,
              backgroundColor: colors.surface,
            }}
          >
            <ScrollView
              contentContainerStyle={{ padding: spacing.lg, paddingBottom: spacing.xxl }}
            >
              {renderValueInspector()}
            </ScrollView>
          </View>
        ) : null}
      </View>

      {/* Edit Input & Re-run Modal */}
      <Modal
        visible={editModalOpen}
        transparent
        animationType="slide"
        onRequestClose={() => setEditModalOpen(false)}
      >
        <KeyboardAvoidingView
          behavior={Platform.OS === 'ios' ? 'padding' : undefined}
          style={{
            flex: 1,
            backgroundColor: colors.overlay,
            justifyContent: 'flex-end',
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close input override modal"
            onPress={() => setEditModalOpen(false)}
            style={{ flex: 1 }}
          />
          <View
            style={{
              maxHeight: '82%',
              backgroundColor: colors.surface,
              borderTopLeftRadius: radius.lg,
              borderTopRightRadius: radius.lg,
              borderTopWidth: 1,
              borderColor: colors.border,
              padding: spacing.lg,
              gap: spacing.md,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
                <Icon name="edit" size={16} color={colors.accent} />
                <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                  Edit Input &amp; Re-run ({currentEvent?.step_id})
                </Text>
              </View>
              <Pressable
                accessibilityRole="button"
                onPress={() => setEditModalOpen(false)}
                style={{
                  width: 32,
                  height: 32,
                  borderRadius: radius.sm,
                  alignItems: 'center',
                  justifyContent: 'center',
                  backgroundColor: colors.canvas,
                  borderWidth: 1,
                  borderColor: colors.border,
                }}
              >
                <Icon name="close" size={14} color={colors.textSecondary} />
              </Pressable>
            </View>

            <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
              Forks a new child run reusing immutable upstream outputs up to{' '}
              <Text style={typography.mono}>{currentEvent?.step_id}</Text> with these JSON input
              overrides:
            </Text>

            <BridgeTextInput
              value={overrideText}
              onChangeText={(txt) => {
                setOverrideText(txt);
                if (overrideError) setOverrideError(null);
              }}
              multiline
              numberOfLines={8}
              placeholder="{}"
              placeholderTextColor={colors.textMuted}
              style={[
                typography.mono,
                {
                  minHeight: 160,
                  padding: spacing.md,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: overrideError ? colors.dangerBorder : colors.border,
                  backgroundColor: colors.codeBg,
                  color: colors.text,
                  textAlignVertical: 'top',
                },
              ]}
            />

            {overrideError ? (
              <Text style={[typography.caption, { color: colors.danger }]}>{overrideError}</Text>
            ) : null}

            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.canvas,
              }}
            >
              <View style={{ flex: 1 }}>
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                  Run forked replay in Dry-Run mode
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                  Safe simulation with Mutation Plan (zero external writes)
                </Text>
              </View>
              <BridgeSwitch value={overrideDryRun} onValueChange={setOverrideDryRun} />
            </View>

            <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
              <Pressable
                accessibilityRole="button"
                onPress={() => setEditModalOpen(false)}
                style={{
                  minHeight: MIN_TOUCH_TARGET - 6,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  justifyContent: 'center',
                }}
              >
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  Cancel
                </Text>
              </Pressable>
              <Pressable
                accessibilityRole="button"
                disabled={busy}
                onPress={() => void handleSubmitOverrideReplay()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  minHeight: MIN_TOUCH_TARGET - 6,
                  paddingHorizontal: spacing.lg,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: busy ? 0.55 : pressed ? 0.85 : 1,
                })}
              >
                <Icon name="play" size={13} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  {overrideDryRun ? 'Dry-Run Fork' : 'Re-run Live Fork'}
                </Text>
              </Pressable>
            </View>
          </View>
        </KeyboardAvoidingView>
      </Modal>
    </View>
  );
}
