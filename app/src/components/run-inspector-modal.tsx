import * as Linking from 'expo-linking';
import { useLocalSearchParams, useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import {
  formatRunDuration,
  formatTokenCount,
  isRunActive,
  runStateBadge,
} from '@/components/live-run-card';
import { ModalHeader } from '@/components/modal-header';
import { RelativeTime } from '@/components/relative-time';
import { formatSkillModeLabel } from '@/components/settings/project-skills-view';
import { turnCostLabel } from '@/lib/cost';
import { sanitizeHttpUrl } from '@/lib/format';
import { resolveRunScopeLabel } from '@/lib/run-lifecycle';
import {
  isTestToolCall,
  resolveRunContext,
  summarizeRunTimeline,
} from '@/lib/run-summary';
import { useBridgeStore, useRunEvents } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { RunEvent, SteerMode } from '@/types/bridge';

type TimelineFilter = 'all' | 'tools' | 'tests' | 'files' | 'errors';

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
  const { id: routeRunIdParam } = useLocalSearchParams<{ id?: string | string[] }>();
  const routeRunId = Array.isArray(routeRunIdParam) ? routeRunIdParam[0] : routeRunIdParam;
  const {
    agents,
    caller,
    threads,
    items,
    sessionRoutes,
    connectionState,
    activeRuns,
    inspectedRunId: storeInspectedRunId,
    openRunInspector,
    closeRunInspector,
    listRuns,
    fetchRunDetail,
    cancelRun,
    steerRun,
    setActiveChannel,
    copyText,
    showToast,
  } = useBridgeStore();
  const inspectedRunId = storeInspectedRunId ?? (routeRunId ? String(routeRunId) : null);
  const events = useRunEvents(inspectedRunId);

  const dismissInspector = useCallback(() => {
    closeRunInspector();
    if (router.canGoBack()) {
      router.back();
    } else {
      router.replace('/' as never);
    }
  }, [closeRunInspector, router]);

  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [truncated, setTruncated] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [timelineFilter, setTimelineFilter] = useState<TimelineFilter>('all');

  const [steerText, setSteerText] = useState('');
  const [steerMode, setSteerMode] = useState<SteerMode>('queue');
  const [steering, setSteering] = useState(false);
  const [awaitingFollowUp, setAwaitingFollowUp] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const prevConnRef = useRef(connectionState);
  const timelineScrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const showJumpBottomRef = useRef(false);
  const timelineMetricsRef = useRef({ y: 0, contentHeight: 0, layoutHeight: 0 });
  const followUpTimersRef = useRef<ReturnType<typeof setTimeout>[]>([]);

  const updateJumpVisibility = useCallback(() => {
    const { y, contentHeight, layoutHeight } = timelineMetricsRef.current;
    const distanceFromBottom = contentHeight - (y + layoutHeight);
    const away = contentHeight > layoutHeight + 60 && distanceFromBottom > 100;
    if (away !== showJumpBottomRef.current) {
      showJumpBottomRef.current = away;
      setShowJumpBottom(away);
    }
  }, []);

  const handleJumpToBottom = useCallback(() => {
    timelineScrollRef.current?.scrollToEnd({ animated: true });
    if (showJumpBottomRef.current) {
      showJumpBottomRef.current = false;
      setShowJumpBottom(false);
    }
  }, []);

  useEffect(() => {
    timelineMetricsRef.current = { y: 0, contentHeight: 0, layoutHeight: 0 };
    showJumpBottomRef.current = false;
    setShowJumpBottom(false);
  }, [inspectedRunId]);

  const clearFollowUpTimers = useCallback(() => {
    for (const t of followUpTimersRef.current) clearTimeout(t);
    followUpTimersRef.current = [];
    setAwaitingFollowUp(false);
  }, []);

  const run = useMemo(
    () => (inspectedRunId ? activeRuns.find((r) => r.id === inspectedRunId) ?? null : null),
    [activeRuns, inspectedRunId],
  );

  const newerRunForScope = useMemo(() => {
    if (!run) return null;
    const candidates = activeRuns.filter(
      (r) =>
        r.id !== run.id &&
        r.agent_id.toLowerCase() === run.agent_id.toLowerCase() &&
        r.project_slug.toLowerCase() === run.project_slug.toLowerCase() &&
        r.scope_key === run.scope_key &&
        r.started_at > run.started_at,
    );
    if (candidates.length === 0) return null;
    candidates.sort((a, b) => b.started_at.localeCompare(a.started_at));
    return candidates[0] ?? null;
  }, [activeRuns, run]);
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
    clearFollowUpTimers();
    if (!inspectedRunId) return;
    setSteerText('');
    setSteerMode('queue');
    setTimelineFilter('all');
    void loadEvents(0, false);
    return () => clearFollowUpTimers();
  }, [clearFollowUpTimers, inspectedRunId, loadEvents]);

  // Hydrate sibling runs for this same agent + scope so "Newer turn" banner stays accurate
  useEffect(() => {
    if (!run) return;
    void listRuns({
      project: run.project_slug,
      scope_key: run.scope_key,
      agent_id: run.agent_id,
      limit: 5,
    }).catch(() => {});
  }, [listRuns, run?.agent_id, run?.id, run?.project_slug, run?.scope_key]);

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

  // Summarize files touched, commands run, test results, and per-tool durations
  const summary = useMemo(
    () => summarizeRunTimeline(events, runIsActive),
    [events, runIsActive],
  );
  const { toolResultsByCallId, toolDurationsByCallId } = summary;

  const runContext = useMemo(
    () => (run ? resolveRunContext(run, sessionRoutes, items) : null),
    [items, run, sessionRoutes],
  );
  const linkedPrUrl = sanitizeHttpUrl(runContext?.linkedItem?.pr_url);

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

  const filteredTimelineEvents = useMemo(() => {
    if (timelineFilter === 'all') return timelineEvents;
    return timelineEvents.filter((ev) => {
      if (timelineFilter === 'tools') {
        return ev.kind === 'tool_call' || ev.kind === 'tool_result';
      }
      if (timelineFilter === 'tests') {
        return ev.kind === 'tool_call' && isTestToolCall(ev.data.tool, ev.data.summary);
      }
      if (timelineFilter === 'files') {
        return ev.kind === 'tool_call' && ev.data.files.length > 0;
      }
      if (timelineFilter === 'errors') {
        if (ev.kind === 'error') return true;
        if (ev.kind === 'tool_result') return !ev.data.ok;
        if (ev.kind === 'tool_call') {
          const res = toolResultsByCallId.get(ev.data.call_id);
          return Boolean(res && !res.ok);
        }
        return false;
      }
      return true;
    });
  }, [timelineEvents, timelineFilter, toolResultsByCallId]);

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
    const currentRun = run;
    const wasTerminal = !isRunActive(currentRun.state);
    const steeredAtIso = new Date(Date.now() - 2000).toISOString();
    setSteering(true);
    try {
      await steerRun(currentRun.id, steerText.trim(), canInterrupt ? steerMode : 'queue');
      setSteerText('');
      if (timelineFilter !== 'all') {
        setTimelineFilter('all');
      }
      await fetchRunDetail(currentRun.id, {
        after_seq: lastSeqRef.current,
        limit: 500,
      }).catch(() => {});
      setTimeout(() => {
        timelineScrollRef.current?.scrollToEnd({ animated: true });
      }, 60);

      // When steering a finished/failed run, watch briefly for the newly spawned follow-up run
      // and jump straight to it so the operator immediately sees the woken session live.
      if (wasTerminal) {
        clearFollowUpTimers();
        setAwaitingFollowUp(true);
        const delays = [600, 1600, 3200, 5500];
        let switched = false;
        for (let idx = 0; idx < delays.length; idx += 1) {
          const isLast = idx === delays.length - 1;
          const timer = setTimeout(() => {
            if (switched) return;
            void listRuns({
              project: currentRun.project_slug,
              scope_key: currentRun.scope_key,
              agent_id: currentRun.agent_id,
              limit: 5,
            })
              .then((fetched) => {
                if (switched) return;
                const followUp = fetched
                  .filter(
                    (r) =>
                      r.id !== currentRun.id &&
                      r.started_at >= steeredAtIso &&
                      r.started_at > currentRun.started_at,
                  )
                  .sort((a, b) => b.started_at.localeCompare(a.started_at))[0];
                if (followUp) {
                  switched = true;
                  clearFollowUpTimers();
                  openRunInspector(followUp.id);
                  showToast('Session woken — viewing live turn', 'success');
                } else if (isLast) {
                  setAwaitingFollowUp(false);
                }
              })
              .catch(() => {
                if (isLast) setAwaitingFollowUp(false);
              });
          }, delays[idx]);
          followUpTimersRef.current.push(timer);
        }
      }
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
      if (router.canDismiss()) {
        router.dismissAll();
      }
      router.push(
        run.reply_message_seq
          ? (`/thread/${encodeURIComponent(tid)}?seq=${run.reply_message_seq}` as never)
          : (`/thread/${encodeURIComponent(tid)}` as never),
      );
    } else if (ch.startsWith('item:')) {
      router.replace(`/item/${encodeURIComponent(ch.slice('item:'.length))}` as never);
    } else if (ch) {
      setActiveChannel(ch);
      if (router.canDismiss()) {
        router.dismissAll();
      }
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
        const callDurationMs = toolDurationsByCallId.get(ev.data.call_id);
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
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, flexWrap: 'wrap' }}>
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
                  <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Running step" />
                ) : null}
                {callDurationMs != null ? (
                  <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                    {formatRunDuration(callDurationMs)}
                  </Text>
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
              {`Usage · in ${formatTokenCount(ev.data.input_tokens) || '0'} · out ${formatTokenCount(ev.data.output_tokens) || '0'}`}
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

      case 'skills': {
        const truncatedSet = new Set(ev.data.truncated ?? []);
        const dropped = ev.data.dropped ?? 0;
        return (
          <View
            key={ev.seq}
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.accentBorder,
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
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0, flexWrap: 'wrap' }}>
                <Icon name="sparkles" size={13} color={colors.accent} />
                <Badge label={`Skills · ${formatSkillModeLabel(ev.data.mode)}`} tone="accent" />
                {dropped > 0 ? (
                  <Badge label={`+${dropped} omitted`} tone="warning" />
                ) : null}
              </View>
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {clock}
              </Text>
            </View>
            {ev.data.skills.length > 0 ? (
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                {ev.data.skills.map((name) => {
                  const wasTruncated = truncatedSet.has(name);
                  return (
                    <Badge
                      key={name}
                      label={wasTruncated ? `${name} · truncated` : name}
                      tone={wasTruncated ? 'warning' : 'neutral'}
                    />
                  );
                })}
              </View>
            ) : (
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                No skills fit within the prompt budget.
              </Text>
            )}
          </View>
        );
      }
    }
  };

  return (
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
            onPress={dismissInspector}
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
                      ? run.runtime
                        ? `Live · ${run.runtime}`
                        : 'Live'
                      : `Summary on completion · ${run.runtime || 'driver'}`
                  }
                  tone={run.streams_events ? 'accent' : 'muted'}
                  icon={run.streams_events ? 'broadcast' : undefined}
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
                {!active || run.cost_usd != null ? (
                  <Badge
                    label={turnCostLabel(run.cost_usd)}
                    tone={run.cost_usd != null ? 'neutral' : 'muted'}
                  />
                ) : null}
              </View>

              {/* Active Project Skills Chips */}
              {summary.skillsUsed && (summary.skillsUsed.skills.length > 0 || summary.skillsUsed.dropped > 0) ? (
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs }}>
                  <Badge
                    label={`Skills · ${formatSkillModeLabel(summary.skillsUsed.mode)}`}
                    tone="accent"
                    icon="sparkles"
                  />
                  {summary.skillsUsed.skills.map((name) => {
                    const wasTruncated = summary.skillsUsed!.truncated.includes(name);
                    return (
                      <Badge
                        key={name}
                        label={wasTruncated ? `${name} · truncated` : name}
                        tone={wasTruncated ? 'warning' : 'neutral'}
                      />
                    );
                  })}
                  {summary.skillsUsed.dropped > 0 ? (
                    <Badge label={`+${summary.skillsUsed.dropped} omitted`} tone="muted" />
                  ) : null}
                </View>
              ) : null}

              {/* Linked Item, PR & Branch Context Strip */}
              {runContext && (runContext.linkedItem || runContext.branch) ? (
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs }}>
                  {runContext.linkedItem ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => {
                        const targetId = runContext.linkedItem!.id;
                        closeRunInspector();
                        router.replace(`/item/${encodeURIComponent(targetId)}` as never);
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 4,
                        borderRadius: radius.sm,
                        backgroundColor: colors.accentSoft,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        maxWidth: '100%',
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Icon name="link" size={12} color={colors.accent} />
                      <Text
                        numberOfLines={1}
                        style={[typography.caption, { color: colors.accent, fontWeight: '700', flexShrink: 1 }]}
                      >
                        {runContext.linkedItem.pr_number != null
                          ? `PR #${runContext.linkedItem.pr_number} · ${runContext.linkedItem.title}`
                          : runContext.linkedItem.title}
                      </Text>
                      <Icon name="chevron-right" size={12} color={colors.accent} />
                    </Pressable>
                  ) : null}

                  {runContext.branch ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={`Copy branch ${runContext.branch}`}
                      onPress={() => void copyText(runContext.branch!, 'Copied branch name')}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 4,
                        borderRadius: radius.sm,
                        backgroundColor: colors.codeBg,
                        borderWidth: 1,
                        borderColor: colors.borderSubtle,
                        maxWidth: '100%',
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Icon name="code-branch" size={12} color={colors.textSecondary} />
                      <Text
                        numberOfLines={1}
                        style={[typography.mono, { color: colors.textSecondary, fontSize: 11.5, flexShrink: 1 }]}
                      >
                        {runContext.branch}
                      </Text>
                      <Icon name="copy" size={11} color={colors.textMuted} />
                    </Pressable>
                  ) : null}

                  {linkedPrUrl ? (
                    <Pressable
                      accessibilityRole="link"
                      onPress={() => void Linking.openURL(linkedPrUrl)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 4,
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 4,
                        borderRadius: radius.sm,
                        backgroundColor: colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: colors.border,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Icon name="external-link" size={11} color={colors.textSecondary} />
                      <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                        GitHub
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              ) : null}
            </View>

            {/* Chronological Event Timeline */}
            <View style={{ flex: 1, position: 'relative' }}>
            <ScrollView
              ref={timelineScrollRef}
              style={{ flex: 1 }}
              keyboardDismissMode={Platform.OS === 'ios' ? 'interactive' : 'on-drag'}
              keyboardShouldPersistTaps="handled"
              scrollEventThrottle={64}
              onScroll={(e) => {
                timelineMetricsRef.current.y = e.nativeEvent.contentOffset.y;
                timelineMetricsRef.current.contentHeight = e.nativeEvent.contentSize.height;
                timelineMetricsRef.current.layoutHeight = e.nativeEvent.layoutMeasurement.height;
                updateJumpVisibility();
              }}
              onContentSizeChange={(_w, h) => {
                timelineMetricsRef.current.contentHeight = h;
                updateJumpVisibility();
              }}
              onLayout={(e) => {
                timelineMetricsRef.current.layoutHeight = e.nativeEvent.layout.height;
                updateJumpVisibility();
              }}
              contentContainerStyle={{
                padding: spacing.lg,
                gap: spacing.sm,
                paddingBottom: spacing.xl + 36,
                maxWidth: 860,
                width: '100%',
                alignSelf: 'center',
              }}
            >
              {/* Newer Turn Available / Waking Session Banner */}
              {awaitingFollowUp ? (
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.sm,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm,
                    borderRadius: radius.md,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                  }}
                >
                  <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Waking session" />
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600', flex: 1 }]}>
                    Waking session for your follow-up note…
                  </Text>
                </View>
              ) : newerRunForScope ? (
                (() => {
                  const newerBadge = runStateBadge(newerRunForScope);
                  const newerActive = isRunActive(newerRunForScope.state);
                  return (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => openRunInspector(newerRunForScope.id)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm,
                        borderRadius: radius.md,
                        backgroundColor: newerActive ? colors.accentSoft : colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: newerActive ? colors.accentBorder : colors.border,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
                        <Badge
                          label={newerActive ? 'Newer turn · Live' : `Newer turn · ${newerBadge.label}`}
                          tone={newerBadge.tone}
                        />
                        <RelativeTime
                          iso={newerRunForScope.started_at}
                          style={[typography.caption, { color: colors.textSecondary }]}
                        />
                      </View>
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 3 }}>
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                          View latest
                        </Text>
                        <Icon name="chevron-right" size={13} color={colors.accent} />
                      </View>
                    </Pressable>
                  );
                })()
              ) : null}

              {/* Session Activity Summary: Files Touched, Commands Run, Test Results */}
              {summary.toolCallCount > 0 || summary.errorCount > 0 ? (
                <View
                  style={{
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor:
                      summary.testFailed > 0 || summary.errorCount > 0
                        ? colors.dangerBorder
                        : colors.border,
                    padding: spacing.md,
                    gap: spacing.sm,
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
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      Session Summary
                    </Text>
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                      <Badge label={`${summary.toolCallCount} tools`} tone="neutral" />
                      {summary.commands.length > 0 ? (
                        <Badge
                          label={`${summary.commands.length} ${summary.commands.length === 1 ? 'cmd' : 'cmds'}`}
                          tone="neutral"
                          icon="terminal"
                        />
                      ) : null}
                      {summary.filesTouched.length > 0 ? (
                        <Badge
                          label={`${summary.filesTouched.length} ${summary.filesTouched.length === 1 ? 'file' : 'files'}`}
                          tone="accent"
                          icon="file"
                        />
                      ) : null}
                      {summary.testPassed > 0 ? (
                        <Badge label={`${summary.testPassed} passed`} tone="success" icon="check" />
                      ) : null}
                      {summary.testFailed > 0 ? (
                        <Badge label={`${summary.testFailed} failed`} tone="danger" icon="alert" />
                      ) : null}
                      {summary.testRunning > 0 ? (
                        <Badge label={`${summary.testRunning} running`} tone="accent" icon="clock" />
                      ) : null}
                    </View>
                  </View>

                  {summary.tests.length > 0 ? (
                    <View style={{ gap: 4 }}>
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                        TESTS &amp; CHECKS
                      </Text>
                      {summary.tests.slice(-6).map((t) => (
                        <View
                          key={t.callId}
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: spacing.xs,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 5,
                            borderRadius: radius.xs,
                            backgroundColor:
                              t.ok === false
                                ? colors.dangerSoft
                                : t.ok === true
                                  ? colors.successSoft
                                  : colors.surfaceRaised,
                            borderWidth: 1,
                            borderColor:
                              t.ok === false
                                ? colors.dangerBorder
                                : t.ok === true
                                  ? colors.successBorder
                                  : colors.borderSubtle,
                          }}
                        >
                          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
                            <Icon
                              name={t.ok === true ? 'check' : t.ok === false ? 'alert' : 'clock'}
                              size={12}
                              color={
                                t.ok === true
                                  ? colors.success
                                  : t.ok === false
                                    ? colors.danger
                                    : active
                                      ? colors.accent
                                      : colors.textMuted
                              }
                            />
                            <Text
                              numberOfLines={1}
                              style={[typography.mono, { color: colors.text, fontSize: 11.5, flex: 1 }]}
                            >
                              {t.summary}
                            </Text>
                          </View>
                          {t.durationMs != null ? (
                            <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10.5 }]}>
                              {formatRunDuration(t.durationMs)}
                            </Text>
                          ) : null}
                        </View>
                      ))}
                    </View>
                  ) : null}

                  {summary.filesTouched.length > 0 ? (
                    <View style={{ gap: 4 }}>
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                        FILES TOUCHED
                      </Text>
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                        {summary.filesTouched.slice(0, 16).map((file) => (
                          <Pressable
                            key={file}
                            accessibilityRole="button"
                            onPress={() => void copyText(file, 'Copied file path')}
                            style={{
                              paddingHorizontal: 7,
                              paddingVertical: 3,
                              borderRadius: radius.xs,
                              backgroundColor: colors.codeBg,
                              borderWidth: 1,
                              borderColor: colors.borderSubtle,
                            }}
                          >
                            <Text style={[typography.mono, { fontSize: 11, color: colors.textSecondary }]}>
                              {file}
                            </Text>
                          </Pressable>
                        ))}
                        {summary.filesTouched.length > 16 ? (
                          <Text style={[typography.caption, { color: colors.textMuted, alignSelf: 'center' }]}>
                            {`+${summary.filesTouched.length - 16} more`}
                          </Text>
                        ) : null}
                      </View>
                    </View>
                  ) : null}
                </View>
              ) : null}

              {/* Timeline Filter Pills */}
              {timelineEvents.length > 0 ? (
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {(
                    [
                      { id: 'all', label: `All (${timelineEvents.length})` },
                      { id: 'tools', label: `Tools (${summary.toolCallCount})` },
                      ...(summary.tests.length > 0
                        ? [{ id: 'tests' as const, label: `Tests (${summary.tests.length})` }]
                        : []),
                      ...(summary.filesTouched.length > 0
                        ? [{ id: 'files' as const, label: `Files (${summary.filesTouched.length})` }]
                        : []),
                      ...(summary.toolErrorCount + summary.errorCount > 0
                        ? [
                            {
                              id: 'errors' as const,
                              label: `Errors (${summary.toolErrorCount + summary.errorCount})`,
                            },
                          ]
                        : []),
                    ] as { id: TimelineFilter; label: string }[]
                  ).map((pill) => {
                    const selected = timelineFilter === pill.id;
                    return (
                      <Pressable
                        key={pill.id}
                        accessibilityRole="button"
                        onPress={() => setTimelineFilter(pill.id)}
                        style={{
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 4,
                          borderRadius: radius.full,
                          backgroundColor: selected ? colors.accentSoft : colors.surface,
                          borderWidth: 1,
                          borderColor: selected ? colors.accentBorder : colors.border,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: selected ? colors.accent : colors.textSecondary,
                              fontWeight: selected ? '700' : '500',
                            },
                          ]}
                        >
                          {pill.label}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
              ) : null}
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
                  <BridgeLoader size="lg" framed label="Loading run timeline…" />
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
              ) : filteredTimelineEvents.length === 0 ? (
                <View
                  style={{
                    padding: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                    alignItems: 'center',
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    No timeline events match this filter.
                  </Text>
                </View>
              ) : (
                filteredTimelineEvents.map(renderEventRow)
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

            {showJumpBottom ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Jump to bottom"
                onPress={handleJumpToBottom}
                style={({ pressed }) => ({
                  position: 'absolute',
                  right: spacing.md,
                  bottom: spacing.md,
                  width: 40,
                  height: 40,
                  borderRadius: 20,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  boxShadow: colors.shadowCard,
                  alignItems: 'center',
                  justifyContent: 'center',
                  opacity: pressed ? 0.78 : 0.96,
                  zIndex: 20,
                })}
              >
                <Icon name="chevron-down" size={20} color={colors.accent} />
              </Pressable>
            ) : null}
            </View>

            {/* Live Steer / Queue Control Bar (admin or run triggerer only) */}
            {canControlRun ? (
              <>
                <View
                  style={{
                    backgroundColor: colors.surface,
                    borderTopWidth: 1,
                    borderTopColor: colors.border,
                    paddingHorizontal: spacing.lg,
                    paddingTop: spacing.sm,
                    paddingBottom: spacing.sm,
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
                  <BridgeTextInput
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
                      <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Sending steer note" />
                    ) : (
                      <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                        {steerMode === 'interrupt' ? 'Interrupt' : 'Queue'}
                      </Text>
                    )}
                  </Pressable>
                </View>
                </View>
                <KeyboardSpacer
                  closedHeight={Platform.OS === 'web' ? 0 : Math.max(insets.bottom, spacing.sm)}
                  backgroundColor={colors.surface}
                />
              </>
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
            <BridgeLoader size="lg" framed label="Loading run…" />
          </View>
        )}
    </View>
  );
}
