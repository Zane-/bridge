import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import {
  formatRunDuration,
  formatTokenCount,
  formatUsd,
  isRunActive,
  runStateBadge,
} from '@/components/live-run-card';
import { ModalHeader } from '@/components/modal-header';
import { RelativeTime } from '@/components/relative-time';
import { resolveRunScopeLabel } from '@/lib/run-lifecycle';
import { useBridgeStore, useRunEvents } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { RunEvent, SteerMode } from '@/types/bridge';

function formatEventClock(iso: string): string {
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return '';
  const d = new Date(ts);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  const ss = String(d.getSeconds()).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
}

export function RunInspectorModal() {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const {
    agents,
    caller,
    threads,
    items,
    connectionState,
    activeRuns,
    inspectedRunId,
    closeRunInspector,
    fetchRunDetail,
    cancelRun,
    steerRun,
    setActiveChannel,
    showToast,
  } = useBridgeStore();
  const events = useRunEvents(inspectedRunId);

  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [truncated, setTruncated] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [steerText, setSteerText] = useState('');
  const [steerMode, setSteerMode] = useState<SteerMode>('queue');
  const [steering, setSteering] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const prevConnRef = useRef(connectionState);

  const run = useMemo(
    () => (inspectedRunId ? activeRuns.find((r) => r.id === inspectedRunId) ?? null : null),
    [activeRuns, inspectedRunId],
  );
  const lastSeqRef = useRef(0);
  lastSeqRef.current = events.length > 0 ? events[events.length - 1]!.seq : 0;

  const loadEvents = useCallback(
    async (afterSeq?: number, append = false) => {
      if (!inspectedRunId) return;
      if (append) setLoadingMore(true);
      else {
        setLoading(true);
        setLoadError(null);
      }
      try {
        const res = await fetchRunDetail(inspectedRunId, {
          after_seq: afterSeq,
          limit: 500,
        });
        setHasMore(Boolean(res.has_more));
        setTruncated(Boolean(res.truncated));
      } catch (err) {
        if (!append) {
          setLoadError(err instanceof Error ? err.message : 'Failed to load run timeline');
        }
      } finally {
        if (append) setLoadingMore(false);
        else setLoading(false);
      }
    },
    [fetchRunDetail, inspectedRunId],
  );

  // Initial replay on open
  useEffect(() => {
    if (!inspectedRunId) return;
    setSteerText('');
    setSteerMode('queue');
    void loadEvents(0, false);
  }, [inspectedRunId, loadEvents]);

  // Catch up missed events after SSE reconnect
  useEffect(() => {
    const prev = prevConnRef.current;
    prevConnRef.current = connectionState;
    if (!inspectedRunId || prev === 'live' || connectionState !== 'live') return;
    void loadEvents(lastSeqRef.current, true);
  }, [connectionState, inspectedRunId, loadEvents]);

  // Native iOS/Android incremental catch-up while inspecting an active run
  const runIsActive = run ? isRunActive(run.state) : false;
  useEffect(() => {
    if (Platform.OS === 'web' || !inspectedRunId || !runIsActive) return undefined;
    const timer = setInterval(() => {
      void fetchRunDetail(inspectedRunId, {
        after_seq: lastSeqRef.current,
        limit: 500,
      })
        .then((res) => {
          setHasMore(Boolean(res.has_more));
          setTruncated(Boolean(res.truncated));
        })
        .catch(() => {});
    }, 2500);
    return () => clearInterval(timer);
  }, [fetchRunDetail, inspectedRunId, runIsActive]);

  // Index tool_results by call_id so each tool_call card displays its live completion status inline
  const toolResultsByCallId = useMemo(() => {
    const map = new Map<
      string,
      { ok: boolean; exit_code?: number | null; summary?: string | null }
    >();
    for (const ev of events) {
      if (ev.kind === 'tool_result') {
        map.set(ev.data.call_id, {
          ok: ev.data.ok,
          exit_code: ev.data.exit_code,
          summary: ev.data.summary,
        });
      }
    }
    return map;
  }, [events]);

  const timelineEvents = useMemo(() => {
    const callIds = new Set<string>();
    for (const ev of events) {
      if (ev.kind === 'tool_call') callIds.add(ev.data.call_id);
    }
    // Hide matched tool_result rows since they render inline on their matching tool_call card
    return events.filter(
      (ev) => !(ev.kind === 'tool_result' && callIds.has(ev.data.call_id)),
    );
  }, [events]);

  const agent = useMemo(
    () =>
      run
        ? agents.find((a) => a.agent_id.toLowerCase() === run.agent_id.toLowerCase())
        : undefined,
    [agents, run],
  );
  const displayName = agent?.display_name || run?.agent_id || 'Agent';
  const scopeLabel = useMemo(
    () => (run ? resolveRunScopeLabel(run.scope_key, threads, items) : ''),
    [items, run, threads],
  );
  const active = run ? isRunActive(run.state) : false;
  const canInterrupt = run ? run.state === 'claimed' || run.state === 'running' : false;

  useEffect(() => {
    if (!canInterrupt && steerMode === 'interrupt') {
      setSteerMode('queue');
    }
  }, [canInterrupt, steerMode]);

  const canControlRun = Boolean(
    run &&
      (caller?.role === 'admin' ||
        (caller?.agent_id &&
          caller.agent_id.toLowerCase() === run.trigger_author_id.toLowerCase())),
  );
  const canCancel = Boolean(run && active && !run.cancel_requested_at && canControlRun);

  const handleCancel = async () => {
    if (!run || !canCancel || cancelling) return;
    setCancelling(true);
    try {
      await cancelRun(run.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to cancel run', 'danger');
    } finally {
      setCancelling(false);
    }
  };

  const handleSteer = async () => {
    if (!run || !steerText.trim() || steering) return;
    setSteering(true);
    try {
      await steerRun(run.id, steerText.trim(), canInterrupt ? steerMode : 'queue');
      setSteerText('');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Steering not available yet', 'warning');
    } finally {
      setSteering(false);
    }
  };

  const handleJumpToReply = () => {
    if (!run) return;
    const ch = run.reply_channel || '';
    closeRunInspector();
    if (ch.startsWith('thread:')) {
      const tid = ch.slice('thread:'.length);
      router.push(
        run.reply_message_seq
          ? (`/thread/${encodeURIComponent(tid)}?seq=${run.reply_message_seq}` as never)
          : (`/thread/${encodeURIComponent(tid)}` as never),
      );
    } else if (ch.startsWith('item:')) {
      router.push(`/item/${encodeURIComponent(ch.slice('item:'.length))}` as never);
    } else if (ch) {
      setActiveChannel(ch);
      router.push('/chat');
    }
  };

  const renderEventRow = (ev: RunEvent) => {
    const clock = formatEventClock(ev.ts);
    switch (ev.kind) {
      case 'state':
        return (
          <View
            key={ev.seq}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingVertical: 5,
              paddingHorizontal: spacing.sm,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceMuted,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1 }}>
              <Icon name="clock" size={12} color={colors.textMuted} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                {`State → ${ev.data.state.replace('_', ' ')}${ev.data.reason ? ` (${ev.data.reason})` : ''}`}
              </Text>
            </View>
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {clock}
            </Text>
          </View>
        );

      case 'tool_call': {
        const result = toolResultsByCallId.get(ev.data.call_id);
        return (
          <View
            key={ev.seq}
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: result
                ? result.ok
                  ? colors.border
                  : colors.dangerBorder
                : colors.accentBorder,
              padding: spacing.sm + 2,
              gap: 6,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.xs,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
                <Icon name="terminal" size={13} color={colors.accent} />
                <Badge label={ev.data.tool} tone="accent" />
                {result ? (
                  <Badge
                    label={
                      result.ok
                        ? 'OK'
                        : result.exit_code != null
                          ? `Exit ${result.exit_code}`
                          : 'Failed'
                    }
                    tone={result.ok ? 'success' : 'danger'}
                    icon={result.ok ? 'check' : 'alert'}
                  />
                ) : active ? (
                  <ActivityIndicator size="small" color={colors.accent} />
                ) : null}
              </View>
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {clock}
              </Text>
            </View>

            <Text selectable style={[typography.mono, { color: colors.text, fontSize: 12 }]}>
              {ev.data.summary}
            </Text>

            {ev.data.files.length > 0 ? (
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 4 }}>
                {ev.data.files.map((file) => (
                  <View
                    key={file}
                    style={{
                      paddingHorizontal: 6,
                      paddingVertical: 2,
                      borderRadius: radius.xs,
                      backgroundColor: colors.codeBg,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                    }}
                  >
                    <Text style={[typography.mono, { fontSize: 11, color: colors.textSecondary }]}>
                      {file}
                    </Text>
                  </View>
                ))}
              </View>
            ) : null}

            {result?.summary ? (
              <Text
                selectable
                style={[
                  typography.mono,
                  {
                    fontSize: 11.5,
                    color: result.ok ? colors.textMuted : colors.danger,
                  },
                ]}
              >
                {result.summary}
              </Text>
            ) : null}
          </View>
        );
      }

      case 'tool_result':
        return (
          <View
            key={ev.seq}
            style={{
              backgroundColor: ev.data.ok ? colors.surface : colors.dangerSoft,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: ev.data.ok ? colors.border : colors.dangerBorder,
              padding: spacing.sm,
              gap: 4,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
              <Badge
                label={ev.data.ok ? 'Tool OK' : `Tool failed${ev.data.exit_code != null ? ` (${ev.data.exit_code})` : ''}`}
                tone={ev.data.ok ? 'success' : 'danger'}
              />
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {clock}
              </Text>
            </View>
            {ev.data.summary ? (
              <Text selectable style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary }]}>
                {ev.data.summary}
              </Text>
            ) : null}
          </View>
        );

      case 'text':
        return (
          <View
            key={ev.seq}
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              padding: spacing.sm + 2,
              gap: 4,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                Assistant
              </Text>
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {clock}
              </Text>
            </View>
            <Text selectable style={[typography.subhead, { color: colors.text, lineHeight: 20 }]}>
              {ev.data.text}
            </Text>
          </View>
        );

      case 'steer':
        return (
          <View
            key={ev.seq}
            style={{
              backgroundColor: colors.humanSoft,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.humanBorder,
              padding: spacing.sm + 2,
              gap: 4,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                <Badge
                  label={`Steer · ${ev.data.mode}`}
                  tone={ev.data.mode === 'interrupt' ? 'warning' : 'accent'}
                />
                <Text style={[typography.caption, { color: colors.textSecondary }]}>
                  {ev.data.author_id}
                </Text>
              </View>
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {clock}
              </Text>
            </View>
            <Text selectable style={[typography.subhead, { color: colors.text }]}>
              {ev.data.text}
            </Text>
          </View>
        );

      case 'usage':
        return (
          <View
            key={ev.seq}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingVertical: 4,
              paddingHorizontal: spacing.sm,
            }}
          >
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {`Usage · in ${formatTokenCount(ev.data.input_tokens) || '0'} · out ${formatTokenCount(ev.data.output_tokens) || '0'}${ev.data.cost_usd != null ? ` · ${formatUsd(ev.data.cost_usd)}` : ''}`}
            </Text>
            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
              {clock}
            </Text>
          </View>
        );

      case 'error':
        return (
          <View
            key={ev.seq}
            style={{
              backgroundColor: colors.dangerSoft,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
              padding: spacing.sm + 2,
              gap: 4,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
              <Badge label="Error" tone="danger" icon="alert" />
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {clock}
              </Text>
            </View>
            <Text selectable style={[typography.mono, { fontSize: 12, color: colors.danger }]}>
              {ev.data.message}
            </Text>
          </View>
        );
    }
  };

  return (
    <Modal
      visible={Boolean(inspectedRunId)}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'fullScreen'}
      onRequestClose={closeRunInspector}
    >
      <View
        style={{
          flex: 1,
          backgroundColor: colors.canvas,
          paddingTop: Platform.OS === 'ios' ? 0 : insets.top,
        }}
      >
        <ModalHeader
          title="Run Inspector"
          align="center"
          centerClearance={96}
          left={
            run ? (
              <Badge label={runStateBadge(run).label} tone={runStateBadge(run).tone} />
            ) : undefined
          }
          right={
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close run inspector"
              onPress={closeRunInspector}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={22} color={colors.textSecondary} />
            </Pressable>
          }
        />

        {run ? (
          <>
            {/* Run Summary Header */}
            <View
              style={{
                backgroundColor: colors.surface,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
                paddingHorizontal: spacing.lg,
                paddingVertical: spacing.md,
                gap: spacing.sm,
              }}
            >
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                  flexWrap: 'wrap',
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1 }}>
                  <Avatar
                    name={displayName}
                    agentId={run.agent_id}
                    avatarUrl={agent?.avatar_url}
                    size={34}
                    online={active}
                  />
                  <View style={{ flex: 1, minWidth: 0 }}>
                    <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                      {`${displayName} · ${scopeLabel}`}
                    </Text>
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                      <RelativeTime
                        iso={run.started_at}
                        prefix="Started "
                        style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
                      />
                      {run.duration_ms != null ? (
                        <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
                          {`· ${formatRunDuration(run.duration_ms)}`}
                        </Text>
                      ) : null}
                      {run.cost_usd != null ? (
                        <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
                          {`· ${formatUsd(run.cost_usd)}`}
                        </Text>
                      ) : null}
                    </View>
                  </View>
                </View>

                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                  {run.reply_message_seq ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={handleJumpToReply}
                      style={({ pressed }) => ({
                        minHeight: 34,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        justifyContent: 'center',
                        backgroundColor: colors.accentSoft,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                        Jump to Reply
                      </Text>
                    </Pressable>
                  ) : null}

                  {canCancel ? (
                    <Pressable
                      accessibilityRole="button"
                      disabled={cancelling}
                      onPress={() => void handleCancel()}
                      style={({ pressed }) => ({
                        minHeight: 34,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        justifyContent: 'center',
                        backgroundColor: colors.dangerSoft,
                        borderWidth: 1,
                        borderColor: colors.dangerBorder,
                        opacity: cancelling ? 0.5 : pressed ? 0.78 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                        {cancelling ? 'Cancelling…' : 'Cancel Run'}
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              </View>

              {/* Capabilities & Usage Chips */}
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                <Badge
                  label={
                    run.streams_events
                      ? `Live stream · ${run.runtime || 'driver'}`
                      : `Summary on completion · ${run.runtime || 'driver'}`
                  }
                  tone={run.streams_events ? 'accent' : 'muted'}
                />
                <Badge
                  label={run.permission_profile === 'worktree_edit' ? 'Worktree Edit' : 'Read-only'}
                  tone={run.permission_profile === 'worktree_edit' ? 'accent' : 'neutral'}
                />
                {run.input_tokens != null ? (
                  <Badge label={`In ${formatTokenCount(run.input_tokens)}`} tone="neutral" />
                ) : null}
                {run.output_tokens != null ? (
                  <Badge label={`Out ${formatTokenCount(run.output_tokens)}`} tone="neutral" />
                ) : null}
                {run.cache_read_tokens != null && run.cache_read_tokens > 0 ? (
                  <Badge label={`Cache ${formatTokenCount(run.cache_read_tokens)}`} tone="muted" />
                ) : null}
              </View>
            </View>

            {/* Chronological Event Timeline */}
            <ScrollView
              style={{ flex: 1 }}
              contentContainerStyle={{
                padding: spacing.lg,
                gap: spacing.sm,
                paddingBottom: spacing.xl,
                maxWidth: 860,
                width: '100%',
                alignSelf: 'center',
              }}
            >
              {truncated ? (
                <View
                  style={{
                    padding: spacing.sm,
                    borderRadius: radius.sm,
                    backgroundColor: colors.warningSoft,
                    borderWidth: 1,
                    borderColor: colors.warningBorder,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.warning }]}>
                    This run reached the 2,000-event storage cap; later events were omitted.
                  </Text>
                </View>
              ) : null}

              {loading && timelineEvents.length === 0 ? (
                <View style={{ padding: spacing.xxl, alignItems: 'center', gap: spacing.sm }}>
                  <ActivityIndicator color={colors.accent} />
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Loading run timeline…
                  </Text>
                </View>
              ) : loadError && timelineEvents.length === 0 ? (
                <View style={{ padding: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
                  <Text style={[typography.subhead, { color: colors.danger }]}>{loadError}</Text>
                  <Pressable
                    onPress={() => void loadEvents(0, false)}
                    style={{
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.xs + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accent,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      Retry
                    </Text>
                  </Pressable>
                </View>
              ) : timelineEvents.length === 0 ? (
                <View
                  style={{
                    padding: spacing.xl,
                    borderRadius: radius.md,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.border,
                    alignItems: 'center',
                    gap: spacing.xs,
                  }}
                >
                  <Icon name="terminal" size={22} color={colors.textMuted} />
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {active && !run.streams_events
                      ? 'Waiting for turn completion'
                      : 'No events recorded yet'}
                  </Text>
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.textMuted, textAlign: 'center', lineHeight: 18 },
                    ]}
                  >
                    {active && !run.streams_events
                      ? `This runtime (${run.runtime || 'driver'}) records state and usage when the turn finishes.`
                      : 'Live tool calls, assistant output, and usage updates stream here automatically.'}
                  </Text>
                </View>
              ) : (
                timelineEvents.map(renderEventRow)
              )}

              {hasMore ? (
                <Pressable
                  accessibilityRole="button"
                  disabled={loadingMore}
                  onPress={() => {
                    const lastSeq = events.length > 0 ? events[events.length - 1]!.seq : 0;
                    void loadEvents(lastSeq, true);
                  }}
                  style={{
                    alignSelf: 'center',
                    paddingHorizontal: spacing.lg,
                    paddingVertical: spacing.sm,
                    borderRadius: radius.full,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                    {loadingMore ? 'Loading…' : 'Load more events'}
                  </Text>
                </Pressable>
              ) : null}
            </ScrollView>

            {/* Live Steer / Queue Control Bar (admin or run triggerer only) */}
            {canControlRun ? (
              <View
                style={{
                  backgroundColor: colors.surface,
                  borderTopWidth: 1,
                  borderTopColor: colors.border,
                  paddingHorizontal: spacing.lg,
                  paddingTop: spacing.sm,
                  paddingBottom: Math.max(insets.bottom, spacing.md),
                  gap: spacing.xs,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                    Steer:
                  </Text>
                  <Pressable
                    accessibilityRole="radio"
                    accessibilityState={{ checked: steerMode === 'queue' }}
                    onPress={() => setSteerMode('queue')}
                    style={{
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 4,
                      borderRadius: radius.full,
                      backgroundColor: steerMode === 'queue' ? colors.accentSoft : colors.canvas,
                      borderWidth: 1,
                      borderColor: steerMode === 'queue' ? colors.accentBorder : colors.border,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: steerMode === 'queue' ? colors.accent : colors.textSecondary,
                          fontWeight: steerMode === 'queue' ? '700' : '500',
                        },
                      ]}
                    >
                      Queue next turn
                    </Text>
                  </Pressable>

                  {canInterrupt ? (
                    <Pressable
                      accessibilityRole="radio"
                      accessibilityState={{ checked: steerMode === 'interrupt' }}
                      onPress={() => setSteerMode('interrupt')}
                      style={{
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 4,
                        borderRadius: radius.full,
                        backgroundColor:
                          steerMode === 'interrupt' ? colors.warningSoft : colors.canvas,
                        borderWidth: 1,
                        borderColor:
                          steerMode === 'interrupt' ? colors.warningBorder : colors.border,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: steerMode === 'interrupt' ? colors.warning : colors.textSecondary,
                            fontWeight: steerMode === 'interrupt' ? '700' : '500',
                          },
                        ]}
                      >
                        Interrupt &amp; resume
                      </Text>
                    </Pressable>
                  ) : null}
                </View>

                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                  <TextInput
                    value={steerText}
                    onChangeText={setSteerText}
                    placeholder={
                      steerMode === 'interrupt'
                        ? 'Cancel current turn and resume with this guidance…'
                        : 'Queue a follow-up steering note for this session…'
                    }
                    placeholderTextColor={colors.textMuted}
                    editable={!steering}
                    maxLength={4000}
                    style={[
                      typography.body,
                      {
                        flex: 1,
                        minHeight: 40,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.xs + 2,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.canvas,
                        color: colors.text,
                      },
                    ]}
                  />
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Send steering note"
                    disabled={!steerText.trim() || steering}
                    onPress={() => void handleSteer()}
                    style={({ pressed }) => ({
                      minHeight: 40,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.md,
                      justifyContent: 'center',
                      backgroundColor: steerMode === 'interrupt' ? colors.warning : colors.accent,
                      opacity: !steerText.trim() || steering ? 0.45 : pressed ? 0.8 : 1,
                    })}
                  >
                    {steering ? (
                      <ActivityIndicator size="small" color={colors.onAccent} />
                    ) : (
                      <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                        {steerMode === 'interrupt' ? 'Interrupt' : 'Queue'}
                      </Text>
                    )}
                  </Pressable>
                </View>
              </View>
            ) : (
              <View
                style={{
                  backgroundColor: colors.surface,
                  borderTopWidth: 1,
                  borderTopColor: colors.border,
                  paddingHorizontal: spacing.lg,
                  paddingTop: spacing.sm,
                  paddingBottom: Math.max(insets.bottom, spacing.md),
                }}
              >
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Read-only timeline — only admins or the run triggerer can steer or cancel this run.
                </Text>
              </View>
            )}
          </>
        ) : (
          <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <ActivityIndicator color={colors.accent} />
          </View>
        )}
      </View>
    </Modal>
  );
}
