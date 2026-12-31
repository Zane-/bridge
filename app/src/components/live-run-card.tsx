import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import {
  formatRecallModeMeta,
  formatSimilarityPercent,
  isUnsupportedMemoriesError,
  normalizeRunMemoriesResponse,
  summarizeRunMemories,
} from '@/lib/project-memory';
import {
  findSubagentForScope,
  resolveAgentDisplayName,
  resolveRunScopeLabel,
} from '@/lib/run-lifecycle';
import { resolveRunContext, summarizeRunTimeline } from '@/lib/run-summary';
import { useBridgeStore, useRunEvents } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  DispatchRun,
  DispatchRunState,
  MemoryRecallLogEntry,
  RunEvent,
} from '@/types/bridge';

export function isRunActive(state: DispatchRunState): boolean {
  return state === 'queued' || state === 'claimed' || state === 'running';
}

export function runStateBadge(run: DispatchRun): {
  label: string;
  tone: BadgeTone;
  icon?: IconName;
} {
  if (isRunActive(run.state) && run.cancel_requested_at) {
    return { label: 'Cancelling…', tone: 'warning', icon: 'clock' };
  }
  switch (run.state) {
    case 'running':
      return { label: 'In Progress', tone: 'accent' };
    case 'claimed':
      return { label: 'Starting', tone: 'accent' };
    case 'queued':
      return { label: 'Queued', tone: 'neutral', icon: 'clock' };
    case 'succeeded':
      return { label: 'Completed', tone: 'success', icon: 'check' };
    case 'failed':
      return { label: 'Failed', tone: 'danger', icon: 'alert' };
    case 'timed_out':
      return { label: 'Timed out', tone: 'warning', icon: 'alert' };
    case 'cancelled':
      return { label: 'Cancelled', tone: 'muted' };
    case 'retired':
    default:
      return { label: 'Retired', tone: 'muted' };
  }
}

function useLiveElapsedMs(startedAt: string, active: boolean): number | null {
  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    if (!active) return undefined;
    setNowMs(Date.now());
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(id);
  }, [active, startedAt]);

  if (!active) return null;
  const start = Date.parse(startedAt);
  if (!Number.isFinite(start)) return null;
  return Math.max(0, nowMs - start);
}

export function formatRunDuration(ms?: number | null): string {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return '';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  return `${mins}m ${rem}s`;
}

export function formatTokenCount(n?: number | null): string {
  if (n == null || !Number.isFinite(n) || n < 0) return '';
  if (n < 1000) return String(Math.round(n));
  if (n < 1_000_000) return `${(n / 1000).toFixed(1)}k`;
  return `${(n / 1_000_000).toFixed(2)}M`;
}

export function formatRunScope(scopeKey: string): string {
  if (scopeKey.startsWith('pr:')) return `PR #${scopeKey.slice(3)}`;
  if (scopeKey.startsWith('channel:')) return `#${scopeKey.slice(8)}`;
  if (scopeKey.startsWith('thread:')) return `Thread ${scopeKey.slice(7, 15)}`;
  if (scopeKey.startsWith('item:')) return `Item ${scopeKey.slice(5, 13)}`;
  if (scopeKey.startsWith('subagent:')) return 'Subagent';
  return scopeKey;
}

function summarizeLatestEvent(events: RunEvent[]): string | null {
  for (let i = events.length - 1; i >= 0; i -= 1) {
    const ev = events[i];
    if (!ev) continue;
    switch (ev.kind) {
      case 'tool_call':
        return `${ev.data.tool}: ${ev.data.summary}`;
      case 'tool_result':
        if (ev.data.summary) return `${ev.data.ok ? '✓' : '✕'} ${ev.data.summary}`;
        break;
      case 'error':
        return `Error: ${ev.data.message}`;
      case 'text': {
        const line = ev.data.text.trim().split('\n')[0] ?? '';
        if (line) return line;
        break;
      }
      case 'steer':
        return `Steer (${ev.data.mode}): ${ev.data.text}`;
      default:
        break;
    }
  }
  return null;
}

export function LiveRunCard({
  run,
  compact = false,
}: {
  run: DispatchRun;
  compact?: boolean;
}) {
  const { colors } = useAppTheme();
  const {
    api,
    agents,
    humanMembersById,
    caller,
    threads,
    items,
    sessionRoutes,
    subagents,
    openRunInspector,
    cancelRun,
    showToast,
  } = useBridgeStore();
  const events = useRunEvents(run.id);
  const [cancelling, setCancelling] = useState(false);

  // Lazy-fetched collapsible per-run memory recall trace (only requested when expanded)
  const [memoriesOpen, setMemoriesOpen] = useState(false);
  const [memoriesLoading, setMemoriesLoading] = useState(false);
  const [memoriesLoaded, setMemoriesLoaded] = useState(false);
  const [memoriesError, setMemoriesError] = useState<string | null>(null);
  const [runMemories, setRunMemories] = useState<MemoryRecallLogEntry[]>([]);
  const memoriesReqIdRef = useRef(0);

  useEffect(() => {
    setMemoriesOpen(false);
    setMemoriesLoaded(false);
    setMemoriesLoading(false);
    setMemoriesError(null);
    setRunMemories([]);
    memoriesReqIdRef.current += 1;
  }, [run.id]);

  const fetchRunMemories = useCallback(async () => {
    const reqId = memoriesReqIdRef.current + 1;
    memoriesReqIdRef.current = reqId;
    setMemoriesLoading(true);
    setMemoriesError(null);
    try {
      const raw = await api.listRunMemories(run.id);
      if (memoriesReqIdRef.current !== reqId) return;
      setRunMemories(normalizeRunMemoriesResponse(raw));
      setMemoriesLoaded(true);
    } catch (err) {
      if (memoriesReqIdRef.current !== reqId) return;
      if (isUnsupportedMemoriesError(err)) {
        setRunMemories([]);
        setMemoriesLoaded(true);
      } else {
        setMemoriesError(err instanceof Error ? err.message : 'Unable to load memory trace');
      }
    } finally {
      if (memoriesReqIdRef.current === reqId) {
        setMemoriesLoading(false);
      }
    }
  }, [api, run.id]);

  const handleToggleMemoriesTrace = useCallback(() => {
    setMemoriesOpen((prev) => {
      const next = !prev;
      if (next && (!memoriesLoaded || (isRunActive(run.state) && runMemories.length === 0))) {
        void fetchRunMemories();
      }
      return next;
    });
  }, [fetchRunMemories, memoriesLoaded, run.state, runMemories.length]);

  const memoriesSummary = useMemo(() => summarizeRunMemories(runMemories), [runMemories]);

  const agent = useMemo(
    () => agents.find((a) => a.agent_id.toLowerCase() === run.agent_id.toLowerCase()),
    [agents, run.agent_id],
  );
  const displayName = agent?.display_name || run.agent_id;
  const active = isRunActive(run.state);
  const badge = runStateBadge(run);
  const latestPreview = useMemo(() => summarizeLatestEvent(events), [events]);
  const runSummary = useMemo(() => summarizeRunTimeline(events, active), [active, events]);
  const runContext = useMemo(
    () => resolveRunContext(run, sessionRoutes, items),
    [items, run, sessionRoutes],
  );
  const liveElapsedMs = useLiveElapsedMs(run.started_at, active);
  const displayedDurationMs = active ? liveElapsedMs : run.duration_ms;
  const scopeLabel = useMemo(
    () => resolveRunScopeLabel(run.scope_key, threads, items),
    [items, run.scope_key, threads],
  );
  const isSubagentRun = run.scope_key.startsWith('subagent:');
  const matchedSubagent = useMemo(
    () => (isSubagentRun ? findSubagentForScope(run.scope_key, subagents, run.id) : undefined),
    [isSubagentRun, run.id, run.scope_key, subagents],
  );
  const subagentParentDisplay = useMemo(
    () =>
      matchedSubagent
        ? resolveAgentDisplayName(matchedSubagent.parent_agent_id, agents, humanMembersById)
        : null,
    [agents, humanMembersById, matchedSubagent],
  );

  const canCancel =
    active &&
    !run.cancel_requested_at &&
    (caller?.role === 'admin' ||
      (caller?.agent_id &&
        caller.agent_id.toLowerCase() === run.trigger_author_id.toLowerCase()));

  const totalTokens =
    run.input_tokens != null || run.output_tokens != null
      ? (run.input_tokens ?? 0) + (run.output_tokens ?? 0)
      : null;

  const handleCancel = async () => {
    if (!canCancel || cancelling) return;
    setCancelling(true);
    try {
      await cancelRun(run.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to cancel session', 'danger');
    } finally {
      setCancelling(false);
    }
  };

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={`Inspect session by ${displayName}`}
      onPress={() => openRunInspector(run.id)}
      style={({ pressed }) => ({
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: active ? colors.accentBorder : colors.border,
        padding: compact ? spacing.sm + 2 : spacing.md,
        gap: spacing.xs + 2,
        opacity: pressed ? 0.85 : 1,
      })}
    >
      {/* Top Row: Agent + State + Streaming Honesty + Quick Cancel */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
            flex: 1,
            minWidth: 0,
          }}
        >
          <Avatar
            name={displayName}
            agentId={run.agent_id}
            avatarUrl={agent?.avatar_url}
            size={compact ? 26 : 32}
            online={active}
          />
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.xs,
                flexWrap: 'wrap',
              }}
            >
              <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                {displayName}
              </Text>
              {active && !run.cancel_requested_at ? (
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    paddingHorizontal: 8,
                    paddingVertical: 3,
                    borderRadius: radius.full,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                  }}
                >
                  <BridgeLoader size={12} tone="accent" accessibilityLabel={badge.label} />
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.accent, fontWeight: '700', fontSize: 11 },
                    ]}
                  >
                    {badge.label}
                  </Text>
                </View>
              ) : (
                <Badge label={badge.label} tone={badge.tone} icon={badge.icon} />
              )}
            </View>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                flexWrap: 'wrap',
              }}
            >
              {isSubagentRun ? (
                <>
                  <Badge label="Subagent" tone="accent" icon="code-branch" />
                  {subagentParentDisplay ? (
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.caption,
                        { color: colors.textSecondary, fontWeight: '600', flexShrink: 1 },
                      ]}
                    >
                      {`from ${subagentParentDisplay}`}
                    </Text>
                  ) : null}
                </>
              ) : (
                <Text
                  numberOfLines={1}
                  style={[
                    typography.caption,
                    { color: colors.textSecondary, fontWeight: '600', flexShrink: 1 },
                  ]}
                >
                  {scopeLabel}
                </Text>
              )}
              <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {run.permission_profile === 'worktree_edit' ? 'Worktree Edit' : 'Read-only'}
              </Text>
              {active && run.streams_events ? (
                <Badge label="Live" tone="accent" icon="broadcast" />
              ) : !run.streams_events ? (
                <Badge label={run.runtime || 'summary'} tone="muted" />
              ) : null}
              {runContext.branch ? (
                <Badge
                  label={runContext.branch.replace(/^bridge\//, '')}
                  tone="muted"
                  icon="code-branch"
                  mono
                  style={{ maxWidth: 210, flexShrink: 1 }}
                />
              ) : null}
              {runContext.linkedItem?.pr_number != null &&
              !run.scope_key.startsWith('pr:') ? (
                <Badge label={`PR #${runContext.linkedItem.pr_number}`} tone="accent" />
              ) : null}
            </View>
          </View>
        </View>

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          {canCancel ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Cancel session by ${displayName}`}
              disabled={cancelling}
              onPress={(e) => {
                e.stopPropagation?.();
                void handleCancel();
              }}
              style={({ pressed }) => ({
                minHeight: 30,
                paddingHorizontal: spacing.sm,
                borderRadius: radius.sm,
                justifyContent: 'center',
                backgroundColor: colors.dangerSoft,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                opacity: cancelling ? 0.5 : pressed ? 0.78 : 1,
              })}
            >
              {cancelling ? (
                <BridgeLoader size={12} tone="danger" accessibilityLabel="Cancelling run" />
              ) : (
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                  Cancel
                </Text>
              )}
            </Pressable>
          ) : null}
          <Icon name="chevron-right" size={16} color={colors.textMuted} />
        </View>
      </View>

      {/* Latest Live Event Preview or Error — always reserve the 1-line slot while active so card height never jumps mid-run */}
      {active || latestPreview || run.error ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 7,
            paddingHorizontal: spacing.sm,
            paddingVertical: 5,
            borderRadius: radius.sm,
            backgroundColor: run.error ? colors.dangerSoft : colors.surfaceRaised,
            borderWidth: 1,
            borderColor: run.error ? colors.dangerBorder : colors.borderSubtle,
          }}
        >
          {active && !run.error ? (
            <BridgeLoader size={13} tone="accent" accessibilityLabel="Agent running" />
          ) : null}
          <Text
            numberOfLines={1}
            style={[
              typography.mono,
              {
                flex: 1,
                fontSize: 11.5,
                color: run.error ? colors.danger : colors.textSecondary,
              },
            ]}
          >
            {latestPreview ||
              run.error ||
              (run.state === 'queued'
                ? 'Queued…'
                : run.state === 'claimed'
                  ? 'Starting…'
                  : 'Running…')}
          </Text>
        </View>
      ) : null}

      {/* Telemetry Footer */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          flexWrap: 'wrap',
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flexWrap: 'wrap' }}>
          <RelativeTime
            iso={!active && run.finished_at ? run.finished_at : run.started_at}
            prefix={!active && run.finished_at ? 'Finished ' : 'Started '}
            style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
          />
          {displayedDurationMs != null ? (
            <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
              {`· ${formatRunDuration(displayedDurationMs)}`}
            </Text>
          ) : null}
          {totalTokens != null ? (
            <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
              {`· ${formatTokenCount(totalTokens)} tok`}
            </Text>
          ) : null}
          {runSummary.filesTouched.length > 0 ? (
            <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
              {`· ${runSummary.filesTouched.length} ${runSummary.filesTouched.length === 1 ? 'file' : 'files'}`}
            </Text>
          ) : null}
          {runSummary.commands.length > 0 ? (
            <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
              {`· ${runSummary.commands.length} ${runSummary.commands.length === 1 ? 'cmd' : 'cmds'}`}
            </Text>
          ) : null}
          {runSummary.testFailed > 0 ? (
            <Text style={[typography.caption, typography.tabular, { color: colors.danger, fontWeight: '700' }]}>
              {`· ${runSummary.testFailed} failed`}
            </Text>
          ) : runSummary.testPassed > 0 ? (
            <Text style={[typography.caption, typography.tabular, { color: colors.success, fontWeight: '700' }]}>
              {`· ${runSummary.testPassed} passed`}
            </Text>
          ) : null}
        </View>

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={`Toggle memories used in session by ${displayName}`}
            accessibilityState={{ expanded: memoriesOpen }}
            onPress={(e) => {
              e.stopPropagation?.();
              handleToggleMemoriesTrace();
            }}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: 7,
              paddingVertical: 3,
              borderRadius: radius.full,
              borderWidth: 1,
              borderColor: memoriesOpen ? colors.accentBorder : colors.borderSubtle,
              backgroundColor: memoriesOpen ? colors.accentSoft : colors.surfaceRaised,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon
              name="layers"
              size={11}
              color={memoriesOpen ? colors.accent : colors.textSecondary}
            />
            <Text
              style={[
                typography.caption,
                typography.tabular,
                {
                  fontSize: 11,
                  color: memoriesOpen ? colors.accent : colors.textSecondary,
                  fontWeight: '600',
                },
              ]}
            >
              {memoriesLoaded
                ? `Memories used (${memoriesSummary.total})`
                : 'Memories used'}
            </Text>
            <Icon
              name={memoriesOpen ? 'chevron-up' : 'chevron-down'}
              size={10}
              color={memoriesOpen ? colors.accent : colors.textMuted}
            />
          </Pressable>

          <Text style={[typography.caption, typography.tabular, { color: colors.accent, fontWeight: '600' }]}>
            {run.event_count > 0
              ? `${run.event_count} ${run.event_count === 1 ? 'event' : 'events'} · Inspect`
              : 'Inspect timeline'}
          </Text>
        </View>
      </View>

      {/* Collapsible Per-Run Memory Recall Trace */}
      {memoriesOpen ? (
        <Pressable
          onPress={(e) => {
            e.stopPropagation?.();
          }}
          style={{
            padding: spacing.sm,
            borderRadius: radius.sm,
            backgroundColor: colors.canvas,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            gap: 6,
          }}
        >
          {memoriesLoading ? (
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <BridgeLoader size={12} tone="accent" accessibilityLabel="Loading memories used" />
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Loading recalled memories…
              </Text>
            </View>
          ) : memoriesError ? (
            <Text style={[typography.caption, { color: colors.danger }]}>{memoriesError}</Text>
          ) : memoriesSummary.total === 0 ? (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              No project memories were recalled for this run.
            </Text>
          ) : (
            <>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                {memoriesSummary.pinned.length > 0 ? (
                  <Badge
                    label={`${memoriesSummary.pinned.length} pinned`}
                    tone="accent"
                    icon="pin"
                  />
                ) : null}
                {memoriesSummary.ambient.length > 0 ? (
                  <Badge
                    label={`${memoriesSummary.ambient.length} ambient`}
                    tone="success"
                    icon="sparkles"
                  />
                ) : null}
                {memoriesSummary.other.length > 0 ? (
                  <Badge
                    label={`${memoriesSummary.other.length} other`}
                    tone="neutral"
                    icon="layers"
                  />
                ) : null}
              </View>
              {[
                ...memoriesSummary.pinned,
                ...memoriesSummary.ambient,
                ...memoriesSummary.other,
              ].map((entry) => {
                const modeMeta = formatRecallModeMeta(entry.recall_mode);
                return (
                  <View
                    key={`${entry.id}-${entry.memory_id}-${entry.recall_mode}`}
                    style={{
                      paddingTop: 5,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                      gap: 2,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: 5,
                      }}
                    >
                      <Badge label={modeMeta.shortLabel} tone={modeMeta.tone} icon={modeMeta.icon} />
                      <Text
                        numberOfLines={1}
                        style={[
                          typography.caption,
                          { color: colors.text, fontWeight: '600', flexShrink: 1 },
                        ]}
                      >
                        {entry.memory_title}
                      </Text>
                      {entry.score != null ? (
                        <Badge
                          label={formatSimilarityPercent(entry.score)}
                          tone="neutral"
                          mono
                        />
                      ) : null}
                    </View>
                    {entry.reason ? (
                      <Text
                        numberOfLines={2}
                        style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
                      >
                        {entry.reason}
                      </Text>
                    ) : null}
                  </View>
                );
              })}
            </>
          )}
        </Pressable>
      ) : null}
    </Pressable>
  );
}
