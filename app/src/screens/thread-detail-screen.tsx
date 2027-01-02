import * as Haptics from 'expo-haptics';
import { useRouter } from 'expo-router';
import React, {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  AppState,
  FlatList,
  Keyboard,
  type LayoutChangeEvent,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
  Platform,
  Pressable,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { ApprovalCard } from '@/components/approval-card';
import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { Badge } from '@/components/badge';
import { CopyIconButton } from '@/components/copy-button';
import { FlowFixProposalCard } from '@/components/flows/flow-fix-proposal-card';
import { Icon } from '@/components/icon';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
import { isRunActive, LiveRunCard } from '@/components/live-run-card';
import {
  MentionComposer,
  type MentionComposerHandle,
  type ReplyContext,
  useComposerDraft,
} from '@/components/mention-composer';
import {
  buildMessageExcerpt,
  buildQuoteMarkdown,
  buildSendToCandidates,
  MessageActions,
  PinnedMessagesBar,
} from '@/components/message-actions';
import { MessageRow } from '@/components/message-row';
import { NotStartedNotes } from '@/components/not-started-notes';
import { ReadReceiptsStack } from '@/components/read-receipts';
import { RelativeTime } from '@/components/relative-time';
import { RichText } from '@/components/rich-text';
import { SelectTextIconButton } from '@/components/select-text-modal';
import { MemoryEditorModal } from '@/components/settings/memory-editor-modal';
import { ThreadHeaderBar } from '@/components/thread-header-bar';
import { TypingIndicatorBar } from '@/components/typing-indicator-bar';
import { GOAL_DRAFT_THREAD_TAG, isGoalDraftSessionThread } from '@/lib/agent-prompt-creators';
import { formatThreadDeepLink } from '@/lib/bridge-links';
import { hasFlowFixProposalMarker, parseFlowFixProposals } from '@/lib/flow-proposals';
import {
  formatMentionHint,
  getAfterTheFactMentions,
  isHiddenSendToMessage,
} from '@/lib/format';
import type { ThreadSearchCandidate, ThreadSearchMatch } from '@/lib/fuzzy-search';
import {
  buildChannelApprovalIndex,
  collectMissingApprovalIds,
  resolveInlineApproval,
} from '@/lib/inline-approvals';
import { sameNotStarted } from '@/lib/not-started';
import {
  buildMemoryDraftFromMessage,
  canWriteMemories,
  resolveMemoryProjectSlug,
  type MemoryDraft,
} from '@/lib/project-memory';
import {
  computeInitialVisibleStart,
  expandEarlierWindow,
  revealReplyIndex,
  THREAD_LOAD_OLDER_STEP,
  toListIndex,
} from '@/lib/thread-window';
import { useBridgeMedia, useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ApprovalRequest, ForumThread, Message, ThreadWakeMode } from '@/types/bridge';

const THREAD_LIST_FOOTER = <View style={{ height: 48 }} />;
const THREAD_INVERTED_BOTTOM_SPACER = <View style={{ height: spacing.xs }} />;

/**
 * Isolated live-run & scoped-session header section so 2.5s active-run polling and session-route
 * transitions never re-render `ThreadDetailScreen`, `threadHeader`, or the virtualized reply list.
 */
const ThreadLiveStatusSection = React.memo(function ThreadLiveStatusSection({
  threadId,
}: {
  threadId: string;
}) {
  const { colors } = useAppTheme();
  const { activeRuns, sessionRoutes, listRuns, resetSessionRoute, showToast } = useBridgeStore();
  const { agentProfilesById, caller } = useBridgeMedia();
  const [resettingRouteId, setResettingRouteId] = useState<string | null>(null);

  useEffect(() => {
    if (!threadId) return;
    void listRuns({ scope_key: `thread:${threadId}`, limit: 4 }).catch(() => {});
  }, [listRuns, threadId]);

  const threadRoutes = useMemo(() => {
    const scope = `thread:${threadId}`;
    return sessionRoutes.filter((r) => r.scope_key === scope);
  }, [sessionRoutes, threadId]);

  const threadLiveRuns = useMemo(() => {
    const scope = `thread:${threadId}`;
    const matching = activeRuns.filter((r) => r.scope_key === scope);
    const active = matching.filter((r) => isRunActive(r.state));
    if (active.length > 0) return active;
    return matching.slice(0, 1);
  }, [activeRuns, threadId]);

  const handleResetThreadRoute = useCallback(
    async (routeId: string) => {
      if (resettingRouteId) return;
      setResettingRouteId(routeId);
      try {
        await resetSessionRoute(routeId);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to reset session', 'danger');
      } finally {
        setResettingRouteId(null);
      }
    },
    [resetSessionRoute, resettingRouteId, showToast],
  );

  if (threadLiveRuns.length === 0 && threadRoutes.length === 0) {
    return null;
  }

  return (
    <>
      {threadLiveRuns.length > 0 ? (
        <View style={{ gap: spacing.xs }}>
          {threadLiveRuns.map((run) => (
            <LiveRunCard key={run.id} run={run} compact />
          ))}
        </View>
      ) : null}

      {threadRoutes.length > 0 ? (
        <View
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm,
            gap: spacing.xs,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Icon name="terminal" size={13} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Scoped Sessions
            </Text>
          </View>
          {threadRoutes.map((route) => {
            const agent = agentProfilesById.get(route.agent_id.toLowerCase());
            const canReset =
              caller?.role === 'admin' ||
              (caller?.agent_id &&
                caller.agent_id.toLowerCase() === route.agent_id.toLowerCase());
            const isWorktreeEdit = route.permission_profile === 'worktree_edit';
            return (
              <View key={route.id} style={{ gap: 4, paddingTop: 2 }}>
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Text
                    numberOfLines={1}
                    style={[typography.caption, { color: colors.textSecondary, flex: 1, minWidth: 120 }]}
                  >
                    {`${agent?.display_name || route.agent_id} (${route.runtime}) · ${route.turn_count} turns`}
                  </Text>
                  <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs }}>
                    <Badge
                      label={isWorktreeEdit ? 'Worktree Edit' : 'Read-only'}
                      tone={isWorktreeEdit ? 'accent' : 'muted'}
                      icon={isWorktreeEdit ? 'code-branch' : undefined}
                    />
                    <Badge
                      label={route.state.replace('_', ' ')}
                      tone={
                        route.state === 'working'
                          ? 'accent'
                          : route.state === 'failed'
                            ? 'danger'
                            : route.state === 'needs_input'
                              ? 'warning'
                              : 'neutral'
                      }
                    />
                    {canReset ? (
                      <Pressable
                        accessibilityRole="button"
                        disabled={resettingRouteId === route.id}
                        onPress={() => void handleResetThreadRoute(route.id)}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 3,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                          opacity: resettingRouteId === route.id ? 0.5 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.textSecondary }]}>
                          Reset
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>
                </View>
                {route.worktree_branch ? (
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                    <Icon name="code-branch" size={11} color={colors.accent} />
                    <Text
                      numberOfLines={1}
                      selectable={Platform.OS === 'web'}
                      style={[typography.mono, { fontSize: 11, color: colors.textMuted, flex: 1 }]}
                    >
                      {route.worktree_branch}
                    </Text>
                  </View>
                ) : null}
              </View>
            );
          })}
        </View>
      ) : null}
    </>
  );
});

interface ThreadComposerHandle {
  insertQuote: (markdown: string) => void;
  startReply: (context: ReplyContext) => void;
}

const IsolatedThreadComposer = React.memo(
  forwardRef<
    ThreadComposerHandle,
    {
      threadId: string;
      bottomInset: number;
      onPosted: (msg: Message) => void;
    }
  >(function IsolatedThreadComposer({ threadId, bottomInset, onPosted }, ref) {
    const { agents, postMessage, showToast } = useBridgeStore();
    const { draftKey, draft, updateDraft } = useComposerDraft(`thread:${threadId}`);
    const { sending } = draft;
    const visibleDraftKeyRef = useRef(draftKey);
    visibleDraftKeyRef.current = draftKey;
    const composerRef = useRef<MentionComposerHandle>(null);

    useImperativeHandle(
      ref,
      () => ({
        insertQuote: (markdown: string) => {
          updateDraft(({ text }) => ({
            text: text.trim() ? `${text.trimEnd()}\n\n${markdown}` : markdown,
          }));
          requestAnimationFrame(() => composerRef.current?.focus());
        },
        startReply: (context: ReplyContext) => {
          updateDraft(() => ({ reply: context }));
          composerRef.current?.addMention(context.authorId);
          requestAnimationFrame(() => composerRef.current?.focus());
        },
      }),
      [updateDraft],
    );

    const handleSend = useCallback(
      async (composedBody: string) => {
        const body = composedBody.trim();
        if (!body || sending) return false;
        updateDraft(() => ({ sending: true }));
        try {
          const created = await postMessage(`thread:${threadId}`, body, false);
          if (visibleDraftKeyRef.current === draftKey) onPosted(created);
          updateDraft(() => ({ text: '', reply: null }));
        } catch (err) {
          showToast(err instanceof Error ? err.message : 'Failed to send reply', 'danger');
          return false;
        } finally {
          updateDraft(() => ({ sending: false }));
        }
      },
      [draftKey, onPosted, postMessage, sending, showToast, threadId, updateDraft],
    );

    const handleChangeText = useCallback(
      (text: string) => updateDraft(() => ({ text })),
      [updateDraft],
    );

    return (
      <MentionComposer
        ref={composerRef}
        channel={`thread:${threadId}`}
        value={draft.text}
        onChangeText={handleChangeText}
        onSend={handleSend}
        sending={sending}
        placeholder={`Write a reply… (${formatMentionHint(agents, { includeAll: true })})`}
        sendLabel="Post reply"
        sendVariant="icon"
        bottomInset={bottomInset}
        replyContext={draft.reply}
        onClearReply={() => updateDraft(() => ({ reply: null }))}
      />
    );
  }),
);

function sameReadsList(a?: Message['reads'], b?: Message['reads']): boolean {
  const la = a ?? [];
  const lb = b ?? [];
  if (la.length !== lb.length) return false;
  for (let i = 0; i < la.length; i += 1) {
    if (la[i].reader_id !== lb[i].reader_id || la[i].read_at !== lb[i].read_at) {
      return false;
    }
  }
  return true;
}

function sameMentionsList(a?: string[], b?: string[]): boolean {
  const la = a ?? [];
  const lb = b ?? [];
  if (la.length !== lb.length) return false;
  for (let i = 0; i < la.length; i += 1) {
    if (la[i] !== lb[i]) return false;
  }
  return true;
}

function sameMessageSnapshot(a: Message, b: Message): boolean {
  return (
    a.seq === b.seq &&
    a.body === b.body &&
    sameMentionsList(a.mentions, b.mentions) &&
    Boolean(a.pinned) === Boolean(b.pinned) &&
    a.author_display === b.author_display &&
    a.author_role === b.author_role &&
    a.source === b.source &&
    a.created_at === b.created_at &&
    a.external_ref === b.external_ref &&
    sameReadsList(a.reads, b.reads) &&
    sameNotStarted(a.not_started, b.not_started)
  );
}

export function ThreadDetailScreen({
  threadId,
  initialHighlightSeq,
}: {
  threadId: string;
  initialHighlightSeq?: number;
}) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const isNative = Platform.OS !== 'web';
  const { agentProfilesById, humanMembersById, caller, sendMessageTo, sendThreadTo } =
    useBridgeMedia();
  const threadSendToAgents = useMemo(() => {
    const humanIds = new Set<string>(humanMembersById.keys());
    return buildSendToCandidates(agentProfilesById, humanIds, caller?.agent_id);
  }, [agentProfilesById, caller?.agent_id, humanMembersById]);
  const {
    api,
    flowsApi,
    bumpFlowsRevision,
    approvals,
    connectionState,
    refreshAll,
    threads,
    activeProjectSlug,
    followedThreadIds,
    setThreadFollow,
    loadChannelApprovals,
    loadApprovalById,
    messages,
    pinMessage,
    ackMessages,
    updateThread,
    deleteThread,
    copyHandoff,
    copyText,
    showToast,
  } = useBridgeStore();
  const [togglingFollow, setTogglingFollow] = useState(false);
  const [copyingHandoff, setCopyingHandoff] = useState(false);
  const [togglingArchive, setTogglingArchive] = useState(false);
  const [updatingWakeMode, setUpdatingWakeMode] = useState(false);
  const [deletingThread, setDeletingThread] = useState(false);
  const isFollowing = followedThreadIds.includes(threadId);

  const [fetchedThread, setFetchedThread] = useState<ForumThread | null>(null);
  const [fetchedReplies, setFetchedReplies] = useState<Message[]>([]);
  const [visibleStart, setVisibleStart] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [pinningSeq, setPinningSeq] = useState<number | null>(null);
  const [highlightedSeq, setHighlightedSeq] = useState<number | null>(null);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const composerRef = useRef<ThreadComposerHandle>(null);
  const listRef = useRef<FlatList<Message>>(null);
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const initialScrollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const revealScrollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const jumpSettleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const jumpDeadlineTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const jumpingToBottomRef = useRef(false);
  const lastReplyRenderedRef = useRef(false);
  const pendingScrollIndexRef = useRef<number | null>(null);
  const pendingRevealTargetRef = useRef<{ allIndex: number; seq: number | null } | null>(null);
  const visibleStartInitializedRef = useRef(false);
  const consumedInitialSeqRef = useRef<string | null>(null);
  const scrollOffsetRef = useRef(0);
  const contentHeightRef = useRef(0);
  const viewportHeightRef = useRef(0);
  const pinningSeqRef = useRef<number | null>(null);
  pinningSeqRef.current = pinningSeq;
  const prevConnectionRef = useRef(connectionState);
  const prevReplyCacheRef = useRef<Map<number, Message>>(new Map());
  const prevRepliesRef = useRef<Message[]>([]);
  const prevOpMessageRef = useRef<Message | null>(null);
  const prevThreadApprovalsRef = useRef<ApprovalRequest[]>([]);
  const prevUnlinkedApprovalsRef = useRef<ApprovalRequest[]>([]);
  const requestedApprovalIdsRef = useRef<Set<string>>(new Set());
  const opMessageRef = useRef<Message | null>(null);
  const repliesRef = useRef<Message[]>([]);
  const visibleRepliesRef = useRef<Message[]>([]);
  const effectiveVisibleStartRef = useRef(0);
  const threadRef = useRef<ForumThread | null>(null);

  useEffect(() => {
    prevReplyCacheRef.current = new Map();
    prevRepliesRef.current = [];
    prevOpMessageRef.current = null;
    prevThreadApprovalsRef.current = [];
    prevUnlinkedApprovalsRef.current = [];
    requestedApprovalIdsRef.current = new Set();
    visibleStartInitializedRef.current = false;
    pendingRevealTargetRef.current = null;
    jumpingToBottomRef.current = false;
    setVisibleStart(null);
  }, [threadId]);

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current);
      if (initialScrollTimerRef.current) clearTimeout(initialScrollTimerRef.current);
      if (revealScrollTimerRef.current) clearTimeout(revealScrollTimerRef.current);
      if (jumpSettleTimerRef.current) clearTimeout(jumpSettleTimerRef.current);
      if (jumpDeadlineTimerRef.current) clearTimeout(jumpDeadlineTimerRef.current);
    };
  }, []);

  const loadDetail = useCallback(
    async (opts?: { silent?: boolean }) => {
      if (!opts?.silent) {
        setLoading(true);
        setError(null);
      }
      try {
        const detail = await api.getThread(threadId);
        const rawReplies = (detail.replies ?? []).filter((m) => !isHiddenSendToMessage(m));
        setFetchedThread(detail.thread);
        setFetchedReplies(rawReplies);
        if (!visibleStartInitializedRef.current) {
          visibleStartInitializedRef.current = true;
          const opRef = `thread_op:${threadId}`;
          const nonOpCount = rawReplies.filter((m) => m.external_ref !== opRef).length;
          setVisibleStart((prev) =>
            prev !== null ? prev : computeInitialVisibleStart(nonOpCount),
          );
        }
      } catch (err) {
        if (!opts?.silent) {
          setError(err instanceof Error ? err.message : 'Failed to load thread');
        }
      } finally {
        if (!opts?.silent) {
          setLoading(false);
        }
      }
    },
    [api, threadId],
  );

  useEffect(() => {
    void loadDetail();
  }, [loadDetail]);

  // Silently re-sync thread replies & read receipts when returning to foreground or reconnecting.
  useEffect(() => {
    if (Platform.OS === 'web') return undefined;
    let prevState: string = AppState.currentState ?? 'active';
    const sub = AppState.addEventListener('change', (nextState) => {
      const wasBg = prevState !== 'active';
      prevState = nextState;
      if (wasBg && nextState === 'active') {
        void loadDetail({ silent: true });
      }
    });
    return () => sub.remove();
  }, [loadDetail]);

  useEffect(() => {
    const prev = prevConnectionRef.current;
    prevConnectionRef.current = connectionState;
    if (prev !== 'live' && connectionState === 'live') {
      void loadDetail({ silent: true });
    }
  }, [connectionState, loadDetail]);

  const thread = useMemo(
    () => threads.find((t) => t.id === threadId) ?? fetchedThread,
    [threads, threadId, fetchedThread],
  );

  const { opMessage, replies } = useMemo(() => {
    const channel = `thread:${threadId}`;
    const opRef = `thread_op:${threadId}`;
    const bySeq = new Map<number, Message>();
    for (const m of fetchedReplies) bySeq.set(m.seq, m);
    for (const m of messages) {
      if (m.channel !== channel) continue;
      const existing = bySeq.get(m.seq);
      if (!existing) {
        bySeq.set(m.seq, m);
        continue;
      }
      // Union read receipts from both sources so a fresher fetch never loses reads to a staler cache.
      const existingReads = existing.reads ?? [];
      const incomingReads = m.reads ?? [];
      if (existingReads.length === 0) {
        bySeq.set(m.seq, m);
      } else if (incomingReads.length === 0) {
        bySeq.set(m.seq, { ...m, reads: existingReads });
      } else {
        const byReader = new Map<string, { reader_id: string; read_at: string }>();
        for (const r of existingReads) byReader.set(r.reader_id.toLowerCase(), r);
        for (const r of incomingReads) {
          const key = r.reader_id.toLowerCase();
          const prev = byReader.get(key);
          if (!prev || r.read_at < prev.read_at) byReader.set(key, r);
        }
        const mergedReads = Array.from(byReader.values()).sort((a, b) =>
          a.read_at.localeCompare(b.read_at),
        );
        bySeq.set(m.seq, { ...m, reads: mergedReads });
      }
    }
    const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
    const cache = prevReplyCacheRef.current;
    const nextCache = new Map<number, Message>();
    const stabilized = sorted.map((candidate) => {
      const prev = cache.get(candidate.seq);
      const stable = prev && sameMessageSnapshot(prev, candidate) ? prev : candidate;
      nextCache.set(stable.seq, stable);
      return stable;
    });
    prevReplyCacheRef.current = nextCache;

    const rawOp = stabilized.find((m) => m.external_ref === opRef) ?? null;
    const prevOp = prevOpMessageRef.current;
    const op = rawOp && prevOp && rawOp === prevOp ? prevOp : rawOp;
    prevOpMessageRef.current = op;

    const rawFiltered = stabilized.filter(
      (m) => m.external_ref !== opRef && !isHiddenSendToMessage(m),
    );
    const prevReplies = prevRepliesRef.current;
    const identicalReplies =
      prevReplies.length === rawFiltered.length &&
      prevReplies.every((item, idx) => item === rawFiltered[idx]);
    const stableReplies = identicalReplies ? prevReplies : rawFiltered;
    prevRepliesRef.current = stableReplies;

    return { opMessage: op, replies: stableReplies };
  }, [fetchedReplies, messages, threadId]);

  opMessageRef.current = opMessage;
  repliesRef.current = replies;
  threadRef.current = thread;

  const effectiveVisibleStart =
    visibleStart === null
      ? computeInitialVisibleStart(replies.length)
      : Math.min(visibleStart, replies.length);
  const visibleReplies = useMemo(
    () => (effectiveVisibleStart > 0 ? replies.slice(effectiveVisibleStart) : replies),
    [effectiveVisibleStart, replies],
  );
  // On native iOS/Android, render inverted (newest at index 0 = bottom) just like ChatScreen:
  // - Jump to bottom is exact `scrollToOffset({ offset: 0 })` in 1 tap (zero guessing)
  // - Live runs & opening post sit at ListFooterComponent (visual top) -> 0px shift while reading
  // - Loading earlier replies appends at tail (visual top) -> 0px scroll jump
  const listData = useMemo(
    () => (isNative ? visibleReplies.slice().reverse() : visibleReplies),
    [isNative, visibleReplies],
  );
  visibleRepliesRef.current = visibleReplies;
  effectiveVisibleStartRef.current = effectiveVisibleStart;
  const hiddenReplyCount = effectiveVisibleStart;

  const findAgent = useCallback(
    (id: string) => agentProfilesById.get(id.toLowerCase()),
    [agentProfilesById],
  );

  const resolveReplyName = useCallback(
    (msg: Message) => msg.author_display || findAgent(msg.author_id)?.display_name || msg.author_id,
    [findAgent],
  );

  const pinnedReplies = useMemo(() => replies.filter((r) => Boolean(r.pinned)), [replies]);

  // Auto-ack unacked thread opening post + replies while viewing this thread
  useEffect(() => {
    const ackCandidates = opMessage ? [opMessage, ...replies] : replies;
    if (!caller?.agent_id || ackCandidates.length === 0) return undefined;
    const me = caller.agent_id.toLowerCase();
    const unacked = ackCandidates
      .slice(-40)
      .filter(
        (m) =>
          m.author_id.toLowerCase() !== me &&
          !(m.reads ?? []).some((r) => r.reader_id.toLowerCase() === me),
      )
      .map((m) => m.seq);
    if (unacked.length === 0) return undefined;
    const timer = setTimeout(() => {
      void ackMessages(unacked);
    }, 350);
    return () => clearTimeout(timer);
  }, [ackMessages, caller?.agent_id, opMessage, replies]);

  const [memoryDraftToSave, setMemoryDraftToSave] = useState<{
    draft: Partial<MemoryDraft>;
    projectSlug: string;
  } | null>(null);
  const canSaveMemory = canWriteMemories(caller?.role);

  const handleSaveReplyAsMemory = useCallback(
    (msg: Message) => {
      const resolvedSlug = resolveMemoryProjectSlug(
        msg.project_slug,
        thread?.project_slug,
        activeProjectSlug,
      );
      if (!resolvedSlug) return;
      setMemoryDraftToSave({
        projectSlug: resolvedSlug,
        draft: buildMemoryDraftFromMessage({
          body: msg.body,
          authorId: msg.author_id,
          channel: msg.channel,
          seq: msg.seq,
        }),
      });
    },
    [activeProjectSlug, thread?.project_slug],
  );

  const handleTogglePinReply = useCallback(
    async (msg: Message) => {
      if (pinningSeqRef.current !== null) return;
      setPinningSeq(msg.seq);
      try {
        const updated = await pinMessage(msg.seq, !msg.pinned);
        setFetchedReplies((prev) => prev.map((m) => (m.seq === updated.seq ? updated : m)));
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not update pin', 'danger');
      } finally {
        setPinningSeq(null);
      }
    },
    [pinMessage, showToast],
  );

  const handleQuoteReply = useCallback(
    (msg: Message) => {
      const name = resolveReplyName(msg);
      composerRef.current?.insertQuote(buildQuoteMarkdown(name, msg.body));
    },
    [resolveReplyName],
  );

  const handleReplyToMessage = useCallback(
    (msg: Message) => {
      const name = resolveReplyName(msg);
      composerRef.current?.startReply({
        seq: msg.seq,
        authorId: msg.author_id,
        displayName: name,
        excerpt: buildMessageExcerpt(msg.body, 110),
      });
    },
    [resolveReplyName],
  );

  const handleReplyPosted = useCallback(
    (created: Message) => {
      setFetchedReplies((prev) => [...prev, created]);
      if (isNative) {
        requestAnimationFrame(() => {
          listRef.current?.scrollToOffset({ offset: 0, animated: true });
        });
      }
    },
    [isNative],
  );

  const handleTogglePin = useCallback(async () => {
    if (!thread) return;
    try {
      const updated = await updateThread(thread.id, { pinned: !thread.pinned });
      setFetchedThread(updated);
      showToast(updated.pinned ? 'Thread pinned' : 'Thread unpinned', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not update thread', 'danger');
    }
  }, [showToast, thread, updateThread]);

  const handleToggleLock = useCallback(async () => {
    if (!thread) return;
    try {
      const updated = await updateThread(thread.id, { locked: !thread.locked });
      setFetchedThread(updated);
      showToast(updated.locked ? 'Thread locked' : 'Thread unlocked', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not update thread', 'danger');
    }
  }, [showToast, thread, updateThread]);

  const handleSetWakeMode = useCallback(
    async (mode: ThreadWakeMode) => {
      if (!thread || updatingWakeMode) return;
      setUpdatingWakeMode(true);
      try {
        const updated = await updateThread(thread.id, { wake_mode: mode });
        setFetchedThread(updated);
        if (updated.wake_mode !== mode) {
          showToast('Hub needs an update to change Agent wake mode', 'warning');
          return;
        }
        showToast(
          updated.wake_mode === 'all_messages'
            ? 'Agent wake: All messages'
            : 'Agent wake: Direct mentions only',
          'info',
        );
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not update wake mode', 'danger');
      } finally {
        setUpdatingWakeMode(false);
      }
    },
    [showToast, thread, updateThread, updatingWakeMode],
  );

  const handleToggleArchive = useCallback(async () => {
    if (!thread || togglingArchive) return;
    setTogglingArchive(true);
    try {
      const nextArchived = !thread.archived_at;
      const updated = await updateThread(thread.id, { archived: nextArchived });
      setFetchedThread(updated);
      showToast(
        updated.archived_at
          ? 'Thread archived — find it in Archived'
          : 'Thread restored to active list',
        'info',
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not update thread', 'danger');
    } finally {
      setTogglingArchive(false);
    }
  }, [showToast, thread, togglingArchive, updateThread]);

  const handleDeleteThread = useCallback(async () => {
    if (!thread || deletingThread) return;
    setDeletingThread(true);
    try {
      await deleteThread(thread.id);
      showToast('Thread deleted', 'info');
      router.back();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not delete thread', 'danger');
    } finally {
      setDeletingThread(false);
    }
  }, [deleteThread, deletingThread, router, showToast, thread]);

  const keyExtractor = useCallback((item: Message) => String(item.seq), []);

  const getSearchCandidates = useCallback((): ThreadSearchCandidate[] => {
    const out: ThreadSearchCandidate[] = [];
    const curThread = threadRef.current;
    const curOp = opMessageRef.current;
    const curReplies = repliesRef.current;
    if (curThread) {
      const opAuthor = findAgent(curThread.author_id);
      const opName = curOp?.author_display || opAuthor?.display_name || curThread.author_id;
      out.push({
        key: `op-${curThread.id}`,
        seq: curOp?.seq ?? null,
        replyIndex: -1,
        isOpeningPost: true,
        authorId: curThread.author_id,
        authorName: opName,
        avatarUrl: opAuthor?.avatar_url,
        createdAt: curOp?.created_at || curThread.created_at,
        body: `${curThread.title}\n${curThread.body}`,
      });
    }
    for (let i = 0; i < curReplies.length; i += 1) {
      const r = curReplies[i];
      const agent = findAgent(r.author_id);
      out.push({
        key: `seq-${r.seq}`,
        seq: r.seq,
        replyIndex: i,
        isOpeningPost: false,
        authorId: r.author_id,
        authorName: r.author_display || agent?.display_name || r.author_id,
        avatarUrl: agent?.avatar_url,
        createdAt: r.created_at,
        body: r.body,
      });
    }
    return out;
  }, [findAgent]);

  const flashHighlight = useCallback((seq: number | null) => {
    if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current);
    setHighlightedSeq(seq);
    if (seq !== null) {
      highlightTimerRef.current = setTimeout(() => {
        highlightTimerRef.current = null;
        setHighlightedSeq(null);
      }, 2800);
    }
  }, []);

  const cancelJumpToBottom = useCallback(() => {
    jumpingToBottomRef.current = false;
    if (jumpSettleTimerRef.current) {
      clearTimeout(jumpSettleTimerRef.current);
      jumpSettleTimerRef.current = null;
    }
    if (jumpDeadlineTimerRef.current) {
      clearTimeout(jumpDeadlineTimerRef.current);
      jumpDeadlineTimerRef.current = null;
    }
  }, []);

  const scrollToAllReplyIndex = useCallback(
    (allIndex: number, seq: number | null) => {
      cancelJumpToBottom();
      flashHighlight(seq);
      const curStart = effectiveVisibleStartRef.current;
      if (allIndex < curStart) {
        const nextStart = revealReplyIndex(curStart, allIndex);
        pendingRevealTargetRef.current = { allIndex, seq };
        setVisibleStart(nextStart);
        return;
      }
      const listIdx = toListIndex(allIndex, curStart, visibleRepliesRef.current.length, isNative);
      if (listIdx < 0) return;
      pendingScrollIndexRef.current = listIdx;
      listRef.current?.scrollToIndex({
        index: listIdx,
        animated: true,
        viewPosition: isNative ? 0.5 : 0.25,
      });
    },
    [cancelJumpToBottom, flashHighlight, isNative],
  );

  // Execute deferred scroll right after expanding `visibleStart` to reveal an earlier reply.
  useEffect(() => {
    const pending = pendingRevealTargetRef.current;
    if (!pending) return undefined;
    if (pending.allIndex < effectiveVisibleStart) return undefined;
    pendingRevealTargetRef.current = null;
    const listIdx = toListIndex(
      pending.allIndex,
      effectiveVisibleStart,
      visibleReplies.length,
      isNative,
    );
    if (listIdx < 0) return undefined;
    pendingScrollIndexRef.current = listIdx;
    if (revealScrollTimerRef.current) clearTimeout(revealScrollTimerRef.current);
    revealScrollTimerRef.current = setTimeout(() => {
      revealScrollTimerRef.current = null;
      listRef.current?.scrollToIndex({
        index: listIdx,
        animated: true,
        viewPosition: isNative ? 0.5 : 0.25,
      });
    }, 90);
    return undefined;
  }, [effectiveVisibleStart, isNative, visibleReplies.length]);

  const handleSelectSearchMatch = useCallback(
    (match: ThreadSearchMatch) => {
      Keyboard.dismiss();
      const { candidate } = match;
      if (candidate.isOpeningPost || candidate.replyIndex < 0) {
        cancelJumpToBottom();
        flashHighlight(candidate.seq);
        pendingScrollIndexRef.current = null;
        if (isNative) {
          listRef.current?.scrollToEnd({ animated: true });
        } else {
          listRef.current?.scrollToOffset({ offset: 0, animated: true });
        }
        return;
      }
      scrollToAllReplyIndex(candidate.replyIndex, candidate.seq);
    },
    [cancelJumpToBottom, flashHighlight, isNative, scrollToAllReplyIndex],
  );

  // Jump straight to & highlight a searched reply when opened via `?highlightSeq=<seq>`.
  useEffect(() => {
    if (!initialHighlightSeq) return undefined;
    const key = `${threadId}:${initialHighlightSeq}`;
    if (consumedInitialSeqRef.current === key) return undefined;

    if (opMessage && opMessage.seq === initialHighlightSeq) {
      consumedInitialSeqRef.current = key;
      flashHighlight(initialHighlightSeq);
      if (isNative) {
        listRef.current?.scrollToEnd({ animated: true });
      } else {
        listRef.current?.scrollToOffset({ offset: 0, animated: true });
      }
      return undefined;
    }

    const idx = replies.findIndex((r) => r.seq === initialHighlightSeq);
    if (idx === -1) return undefined;

    consumedInitialSeqRef.current = key;
    if (idx < effectiveVisibleStart) {
      scrollToAllReplyIndex(idx, initialHighlightSeq);
      return undefined;
    }

    const listIdx = toListIndex(idx, effectiveVisibleStart, visibleReplies.length, isNative);
    if (listIdx < 0) return undefined;
    flashHighlight(initialHighlightSeq);
    pendingScrollIndexRef.current = listIdx;
    if (initialScrollTimerRef.current) clearTimeout(initialScrollTimerRef.current);
    initialScrollTimerRef.current = setTimeout(() => {
      initialScrollTimerRef.current = null;
      listRef.current?.scrollToIndex({
        index: listIdx,
        animated: true,
        viewPosition: isNative ? 0.5 : 0.25,
      });
    }, 140);
    return undefined;
  }, [
    effectiveVisibleStart,
    flashHighlight,
    initialHighlightSeq,
    isNative,
    opMessage,
    replies,
    scrollToAllReplyIndex,
    threadId,
    visibleReplies.length,
  ]);

  const lastReplySeq = visibleReplies.length > 0 ? visibleReplies[visibleReplies.length - 1].seq : null;

  useEffect(() => {
    lastReplyRenderedRef.current = false;
  }, [lastReplySeq, threadId]);

  const updateJumpBottomVisibility = useCallback(() => {
    if (jumpingToBottomRef.current) return;
    if (isNative) {
      const shouldShow = scrollOffsetRef.current > 220;
      setShowJumpBottom((prev) => (prev === shouldShow ? prev : shouldShow));
      return;
    }
    const contentH = contentHeightRef.current;
    const viewportH = viewportHeightRef.current;
    if (contentH <= 0 || viewportH <= 0) return;
    const distFromBottom = contentH - (scrollOffsetRef.current + viewportH);
    const shouldShow = distFromBottom > 140;
    setShowJumpBottom((prev) => (prev === shouldShow ? prev : shouldShow));
  }, [isNative]);

  const handleListScroll = useCallback(
    (e: NativeSyntheticEvent<NativeScrollEvent>) => {
      const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent;
      scrollOffsetRef.current = contentOffset.y;
      contentHeightRef.current = contentSize.height;
      viewportHeightRef.current = layoutMeasurement.height;
      if (isNative) {
        const shouldShow = contentOffset.y > 220;
        setShowJumpBottom((prev) => (prev === shouldShow ? prev : shouldShow));
        return;
      }
      if (jumpingToBottomRef.current) {
        const dist = contentSize.height - (contentOffset.y + layoutMeasurement.height);
        if (lastReplyRenderedRef.current && dist <= 24) {
          cancelJumpToBottom();
        }
        return;
      }
      updateJumpBottomVisibility();
    },
    [cancelJumpToBottom, isNative, updateJumpBottomVisibility],
  );

  const handleListContentSizeChange = useCallback(
    (_w: number, h: number) => {
      contentHeightRef.current = h;
      if (isNative) return;
      if (jumpingToBottomRef.current) {
        listRef.current?.scrollToEnd({ animated: false });
        if (jumpSettleTimerRef.current) {
          clearTimeout(jumpSettleTimerRef.current);
        }
        jumpSettleTimerRef.current = setTimeout(() => {
          if (jumpingToBottomRef.current && lastReplyRenderedRef.current) {
            listRef.current?.scrollToEnd({ animated: false });
            cancelJumpToBottom();
          }
        }, 180);
        return;
      }
      updateJumpBottomVisibility();
    },
    [cancelJumpToBottom, isNative, updateJumpBottomVisibility],
  );

  const handleListLayout = useCallback(
    (e: LayoutChangeEvent) => {
      viewportHeightRef.current = e.nativeEvent.layout.height;
      updateJumpBottomVisibility();
    },
    [updateJumpBottomVisibility],
  );

  const handleScrollBeginDrag = useCallback(() => {
    pendingScrollIndexRef.current = null;
    cancelJumpToBottom();
  }, [cancelJumpToBottom]);

  const handleScrollToTop = useCallback(() => {
    pendingScrollIndexRef.current = null;
    cancelJumpToBottom();
    if (isNative) {
      listRef.current?.scrollToEnd({ animated: true });
    } else {
      listRef.current?.scrollToOffset({ offset: 0, animated: true });
    }
  }, [cancelJumpToBottom, isNative]);

  const handleScrollToLatest = useCallback(() => {
    pendingScrollIndexRef.current = null;
    if (Platform.OS === 'ios') {
      void Haptics.selectionAsync();
    }
    cancelJumpToBottom();
    setShowJumpBottom(false);

    if (isNative) {
      // On inverted native FlatList, offset 0 is always the exact newest reply at the bottom.
      listRef.current?.scrollToOffset({ offset: 0, animated: true });
      return;
    }

    const count = visibleRepliesRef.current.length;
    if (count === 0) {
      listRef.current?.scrollToEnd({ animated: true });
      return;
    }

    jumpingToBottomRef.current = true;
    jumpDeadlineTimerRef.current = setTimeout(() => {
      cancelJumpToBottom();
      updateJumpBottomVisibility();
    }, 1000);

    if (lastReplyRenderedRef.current || count <= 24) {
      listRef.current?.scrollToEnd({ animated: true });
      jumpSettleTimerRef.current = setTimeout(() => {
        if (jumpingToBottomRef.current) {
          listRef.current?.scrollToEnd({ animated: false });
          cancelJumpToBottom();
        }
      }, 280);
      return;
    }

    const lastIdx = count - 1;
    pendingScrollIndexRef.current = lastIdx;
    listRef.current?.scrollToIndex({ index: lastIdx, animated: false, viewPosition: 1 });
    requestAnimationFrame(() => {
      if (jumpingToBottomRef.current) {
        listRef.current?.scrollToEnd({ animated: true });
      }
    });
  }, [cancelJumpToBottom, isNative, updateJumpBottomVisibility]);

  const handleLoadEarlierReplies = useCallback(() => {
    if (Platform.OS === 'ios') {
      void Haptics.selectionAsync();
    }
    setVisibleStart((prev) => {
      const cur = prev === null ? computeInitialVisibleStart(repliesRef.current.length) : prev;
      return expandEarlierWindow(cur, THREAD_LOAD_OLDER_STEP);
    });
  }, []);

  const handleLoadAllReplies = useCallback(() => {
    if (Platform.OS === 'ios') {
      void Haptics.selectionAsync();
    }
    setVisibleStart(0);
  }, []);

  const handleCopyHandoff = useCallback(() => {
    if (!thread || copyingHandoff) return;
    setCopyingHandoff(true);
    void copyHandoff({ thread_id: thread.id }).finally(() => setCopyingHandoff(false));
  }, [copyHandoff, copyingHandoff, thread]);

  // Hydrate all approval & decision cards (including decided/expired) for this thread in one call.
  useEffect(() => {
    if (!threadId) return;
    void loadChannelApprovals(`thread:${threadId}`, thread?.project_slug);
  }, [loadChannelApprovals, thread?.project_slug, threadId]);

  const threadApprovals = useMemo(() => {
    const channel = `thread:${threadId}`;
    const filtered = approvals.filter(
      (apr) =>
        apr.channel === channel &&
        (!thread?.project_slug || apr.project_slug === thread.project_slug),
    );
    const prev = prevThreadApprovalsRef.current;
    if (prev.length === filtered.length && prev.every((item, idx) => item === filtered[idx])) {
      return prev;
    }
    prevThreadApprovalsRef.current = filtered;
    return filtered;
  }, [approvals, thread?.project_slug, threadId]);

  const { threadApprovalIndex, unlinkedThreadApprovals } = useMemo(() => {
    const channel = `thread:${threadId}`;
    const index = buildChannelApprovalIndex(threadApprovals, channel, thread?.project_slug);
    const replySeqs = new Set<number>(replies.map((r) => r.seq));
    const unlinked: ApprovalRequest[] = [];
    for (const apr of threadApprovals) {
      if (apr.message_seq != null && replySeqs.has(apr.message_seq)) continue;
      if (apr.state === 'pending') {
        unlinked.push(apr);
      }
    }
    const prevUnlinked = prevUnlinkedApprovalsRef.current;
    const stableUnlinked =
      prevUnlinked.length === unlinked.length &&
      prevUnlinked.every((item, idx) => item === unlinked[idx])
        ? prevUnlinked
        : unlinked;
    prevUnlinkedApprovalsRef.current = stableUnlinked;
    return { threadApprovalIndex: index, unlinkedThreadApprovals: stableUnlinked };
  }, [replies, thread?.project_slug, threadApprovals, threadId]);

  useEffect(() => {
    const missingIds = collectMissingApprovalIds(replies, threadApprovalIndex);
    for (const id of missingIds) {
      if (requestedApprovalIdsRef.current.has(id)) continue;
      requestedApprovalIdsRef.current.add(id);
      void loadApprovalById(id);
    }
  }, [loadApprovalById, replies, threadApprovalIndex]);

  const handleJumpToApprovalSeq = useCallback(
    (targetSeq: number) => {
      const currentOp = opMessageRef.current;
      if (currentOp && currentOp.seq === targetSeq) {
        cancelJumpToBottom();
        flashHighlight(targetSeq);
        if (isNative) {
          listRef.current?.scrollToEnd({ animated: true });
        } else {
          listRef.current?.scrollToOffset({ offset: 0, animated: true });
        }
        return;
      }
      const idx = repliesRef.current.findIndex((r) => r.seq === targetSeq);
      if (idx >= 0) {
        scrollToAllReplyIndex(idx, targetSeq);
      }
    },
    [cancelJumpToBottom, flashHighlight, isNative, scrollToAllReplyIndex],
  );

  const handleDryRunFlowProposal = useCallback(
    async (proposalId: string) => {
      const result = await flowsApi.dryRunFixProposal(proposalId);
      bumpFlowsRevision();
      const passed = result.proposal.status === 'dry_run_passed';
      showToast(
        passed ? 'Fix dry-run passed' : 'Fix dry-run finished with issues',
        passed ? 'success' : 'warning',
      );
      return result;
    },
    [bumpFlowsRevision, flowsApi, showToast],
  );

  const handleApplyFlowProposal = useCallback(
    async (proposalId: string) => {
      const result = await flowsApi.applyFixProposal(proposalId);
      bumpFlowsRevision();
      showToast('Fix applied & flow replayed', 'success');
      return result;
    },
    [bumpFlowsRevision, flowsApi, showToast],
  );

  const handleInspectFlowRun = useCallback(
    (runId: string, flowId?: string) => {
      const params = new URLSearchParams({ runId });
      if (flowId) params.set('flowId', flowId);
      router.push(`/(tabs)/flows?${params.toString()}` as never);
    },
    [router],
  );

  const renderReply = useCallback(
    ({ item: reply }: { item: Message }) => {
      if (reply.seq === lastReplySeq) {
        lastReplyRenderedRef.current = true;
      }
      const agent = findAgent(reply.author_id);
      const displayName = reply.author_display || agent?.display_name || reply.author_id;
      const resolved = resolveInlineApproval(reply, threadApprovalIndex);
      const inlineApproval =
        resolved && resolved.mode !== 'missing' ? resolved.approval : null;
      const inlineApprovalMode =
        resolved && resolved.mode !== 'missing' ? resolved.mode : null;
      const replyMemorySlug = resolveMemoryProjectSlug(
        reply.project_slug,
        thread?.project_slug,
        activeProjectSlug,
      );
      return (
        <View style={{ paddingBottom: spacing.sm }}>
          <MessageRow
            item={reply}
            displayName={displayName}
            avatarUrl={agent?.avatar_url}
            agentsById={agentProfilesById}
            pinBusy={pinningSeq === reply.seq}
            variant="card"
            foldLong
            highlighted={highlightedSeq === reply.seq}
            inlineApproval={inlineApproval}
            inlineApprovalMode={inlineApprovalMode}
            onJumpToApprovalSeq={handleJumpToApprovalSeq}
            onDryRunFlowProposal={handleDryRunFlowProposal}
            onApplyFlowProposal={handleApplyFlowProposal}
            onInspectFlowRun={handleInspectFlowRun}
            onQuote={handleQuoteReply}
            onReply={handleReplyToMessage}
            onTogglePin={handleTogglePinReply}
            onSaveAsMemory={
              canSaveMemory && replyMemorySlug ? handleSaveReplyAsMemory : undefined
            }
          />
        </View>
      );
    },
    [
      activeProjectSlug,
      agentProfilesById,
      canSaveMemory,
      findAgent,
      handleApplyFlowProposal,
      handleDryRunFlowProposal,
      handleInspectFlowRun,
      handleJumpToApprovalSeq,
      handleQuoteReply,
      handleReplyToMessage,
      handleSaveReplyAsMemory,
      handleTogglePinReply,
      highlightedSeq,
      lastReplySeq,
      pinningSeq,
      thread?.project_slug,
      threadApprovalIndex,
    ],
  );

  const handleToggleFollow = useCallback(async () => {
    if (togglingFollow) return;
    setTogglingFollow(true);
    try {
      await setThreadFollow(threadId, !isFollowing);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update follow status', 'danger');
    } finally {
      setTogglingFollow(false);
    }
  }, [isFollowing, setThreadFollow, showToast, threadId, togglingFollow]);

  const handleBack = useCallback(() => {
    router.back();
  }, [router]);

  const handleToggleFollowPress = useCallback(() => {
    void handleToggleFollow();
  }, [handleToggleFollow]);

  const handleTogglePinPress = useCallback(() => {
    void handleTogglePin();
  }, [handleTogglePin]);

  const handleToggleLockPress = useCallback(() => {
    void handleToggleLock();
  }, [handleToggleLock]);

  const handleSetWakeModePress = useCallback(
    (mode: ThreadWakeMode) => {
      void handleSetWakeMode(mode);
    },
    [handleSetWakeMode],
  );

  const handleToggleArchivePress = useCallback(() => {
    void handleToggleArchive();
  }, [handleToggleArchive]);

  const handleDeleteThreadPress = useCallback(() => {
    void handleDeleteThread();
  }, [handleDeleteThread]);

  const canWriteThread = caller?.role !== 'read_only';
  const canDeleteThread = Boolean(
    thread &&
      caller &&
      (caller.role === 'admin' || thread.author_id.toLowerCase() === caller.agent_id.toLowerCase()),
  );

  // Never put `gap` on FlatList's contentContainerStyle: VirtualizedList sums cell onLayout
  // heights without CSS gap, causing spacer jumps whenever off-screen rows unmount/remount.
  const listContentContainerStyle = useMemo(
    () =>
      isNative
        ? {
            flexGrow: 1,
            justifyContent: 'flex-end' as const,
            paddingHorizontal: spacing.lg,
            paddingTop: 48,
            paddingBottom: spacing.lg,
            maxWidth: 820,
            width: '100%' as const,
            alignSelf: 'center' as const,
          }
        : {
            padding: spacing.lg,
            paddingBottom: 64,
            maxWidth: 820,
            width: '100%' as const,
            alignSelf: 'center' as const,
          },
    [isNative],
  );

  const threadHeader = useMemo(() => {
    if (!thread) return undefined;
    const threadAuthor = findAgent(thread.author_id);
    const humanAuthor = humanMembersById.get(thread.author_id.toLowerCase());
    const authorName =
      humanAuthor?.display_name || threadAuthor?.display_name || thread.author_id;
    return (
      <View style={{ gap: spacing.lg, marginBottom: spacing.sm }}>
        {/* Opening Post */}
        <View style={{ gap: spacing.sm }}>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {thread.archived_at ? <Badge label="Archived" tone="warning" icon="archive" /> : null}
            {thread.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
            {thread.locked ? <Badge label="Locked" tone="warning" icon="lock" /> : null}
            {thread.wake_mode === 'all_messages' ? (
              <Badge label="All messages" tone="accent" icon="broadcast" />
            ) : null}
            {isGoalDraftSessionThread(thread) ? (
              <>
                <Badge label="Goal Draft" tone="accent" icon="sparkles" />
                {thread.tags
                  .filter((tag) => {
                    const lower = tag.trim().toLowerCase();
                    return lower !== 'goal' && lower !== GOAL_DRAFT_THREAD_TAG;
                  })
                  .map((tag) => (
                    <Badge key={tag} label={`#${tag}`} tone="muted" />
                  ))}
              </>
            ) : (
              <>
                <Badge label={thread.category} tone="neutral" />
                {thread.tags.map((tag) => (
                  <Badge key={tag} label={`#${tag}`} tone="muted" />
                ))}
              </>
            )}
          </View>
          {thread.archived_at ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.sm,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 160 }}>
                <Icon name="archive" size={14} color={colors.warning} />
                <Text style={[typography.caption, { color: colors.warning, fontWeight: '600', flex: 1 }]}>
                  Archived thread — hidden from active Threads
                </Text>
              </View>
              {canWriteThread ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Restore thread"
                  disabled={togglingArchive}
                  onPress={handleToggleArchivePress}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 5,
                    borderRadius: radius.full,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                    borderWidth: 1,
                    borderColor: colors.warningBorder,
                    opacity: togglingArchive ? 0.55 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    {togglingArchive ? 'Restoring…' : 'Restore'}
                  </Text>
                </Pressable>
              ) : null}
            </View>
          ) : null}
          <Text selectable={Platform.OS === 'web'} style={[typography.title, { color: colors.text }]}>
            {thread.title}
          </Text>
          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs + 2 }}>
            <Avatar
              name={authorName}
              agentId={thread.author_id}
              avatarUrl={threadAuthor?.avatar_url}
              size={24}
              isAdmin={Boolean(humanAuthor)}
            />
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {authorName}
            </Text>
            {humanAuthor ? <Badge label="Human" tone="accent" icon="shield" /> : null}
            <RelativeTime
              iso={thread.created_at}
              prefix="· "
              style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
            />
          </View>
        </View>

        <View
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            padding: spacing.lg,
            gap: spacing.sm,
          }}
        >
          {(() => {
            const rawOpBody = thread.body || '';
            const opProposals = hasFlowFixProposalMarker(rawOpBody)
              ? parseFlowFixProposals(rawOpBody)
              : null;
            const hasOpProposals = Boolean(opProposals && opProposals.proposals.length > 0);
            const opDisplayBody = hasOpProposals ? opProposals!.cleanedBody : rawOpBody;
            return (
              <View style={{ gap: spacing.sm }}>
                <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm }}>
                  <View style={{ flex: 1, minWidth: 0 }}>
                    {opDisplayBody.trim().length > 0 || !hasOpProposals ? (
                      <RichText content={opDisplayBody || 'No description provided.'} />
                    ) : null}
                  </View>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
                    <SelectTextIconButton
                      text={opDisplayBody || thread.title}
                      title="Select Opening Post"
                    />
                    <CopyIconButton
                      text={opDisplayBody || thread.title}
                      label="Copy opening post"
                    />
                  </View>
                </View>
                {hasOpProposals
                  ? opProposals!.proposals.map((proposal) => (
                      <FlowFixProposalCard
                        key={proposal.id}
                        embedded={proposal}
                        onDryRunProposal={handleDryRunFlowProposal}
                        onApplyProposal={handleApplyFlowProposal}
                        onInspectRun={handleInspectFlowRun}
                      />
                    ))
                  : null}
              </View>
            );
          })()}
          <NotStartedNotes entries={opMessage?.not_started} agentsById={agentProfilesById} />
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
            }}
          >
            <ReadReceiptsStack
              reads={opMessage?.reads}
              authorId={thread.author_id}
              agentsById={agentProfilesById}
              ringColor={colors.surface}
            />
            <MessageActions
              pinned={thread.pinned}
              onQuote={() => {
                composerRef.current?.insertQuote(
                  buildQuoteMarkdown(authorName, thread.body || thread.title),
                );
              }}
              onReply={
                caller?.agent_id &&
                thread.author_id.toLowerCase() === caller.agent_id.toLowerCase()
                  ? undefined
                  : () => {
                      composerRef.current?.startReply({
                        seq: opMessage?.seq ?? 0,
                        authorId: thread.author_id,
                        displayName: authorName,
                        excerpt: buildMessageExcerpt(thread.body || thread.title, 110),
                      });
                    }
              }
              onCopyLink={() => {
                void copyText(formatThreadDeepLink(thread), 'Copied thread link');
              }}
              onTogglePin={() => void handleTogglePin()}
              onSaveAsMemory={
                (() => {
                  const opMemorySlug = resolveMemoryProjectSlug(
                    thread.project_slug,
                    activeProjectSlug,
                  );
                  if (!canSaveMemory || !opMemorySlug) return undefined;
                  return () =>
                    setMemoryDraftToSave({
                      projectSlug: opMemorySlug,
                      draft: buildMemoryDraftFromMessage({
                        body: thread.body || thread.title,
                        threadTitle: thread.title,
                        authorId: thread.author_id,
                        channel: `thread:${thread.id}`,
                        seq: opMessage?.seq ?? null,
                      }),
                    });
                })()
              }
              onSendTo={
                caller?.role !== 'read_only' && !thread.locked
                  ? async (targets) => {
                      try {
                        const res = await sendThreadTo(thread.id, targets);
                        setFetchedReplies((prev) => {
                          const exists = prev.some((m) => m.seq === res.message.seq);
                          return exists
                            ? prev.map((m) => (m.seq === res.message.seq ? res.message : m))
                            : [...prev, res.message];
                        });
                      } catch (err) {
                        showToast(
                          err instanceof Error ? err.message : 'Failed to send thread to agents',
                          'danger',
                        );
                        throw err;
                      }
                    }
                  : undefined
              }
              sendToAgents={threadSendToAgents}
              existingMentions={opMessage?.mentions}
            />
          </View>
          {opMessage ? (() => {
            const extra = getAfterTheFactMentions(
              opMessage.body,
              opMessage.mentions,
              agentProfilesById,
            );
            if (extra.length === 0) return null;
            return (
              <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 4 }}>
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: 4,
                    paddingHorizontal: 7,
                    paddingVertical: 2,
                    borderRadius: radius.full,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                  }}
                >
                  <Icon name="paperplane" size={10} color={colors.accent} />
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.accent, fontSize: 11, fontWeight: '600' },
                    ]}
                  >
                    Sent to{' '}
                    {extra
                      .map((h) =>
                        h.toLowerCase() === 'all'
                          ? 'Everyone'
                          : agentProfilesById.get(h.toLowerCase())?.display_name || `@${h}`,
                      )
                      .join(', ')}
                  </Text>
                </View>
              </View>
            );
          })() : null}
        </View>

        {/* Live Runs & Bound Scoped Sessions — isolated so 2.5s polling never re-renders the list */}
        <ThreadLiveStatusSection threadId={thread.id} />

        {/* Pending Decisions & Approvals not yet tied to a reply message */}
        {unlinkedThreadApprovals.length > 0 ? (
          <View style={{ gap: spacing.sm }}>
            {unlinkedThreadApprovals.map((apr) => (
              <ApprovalCard key={apr.id} approval={apr} compact />
            ))}
          </View>
        ) : null}

        {/* Replies Heading + Collapsible Earlier-History Window Control */}
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            {`Replies (${replies.length})`}
          </Text>
          {hiddenReplyCount > 0 ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.sm,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                {`${hiddenReplyCount} earlier ${hiddenReplyCount === 1 ? 'reply' : 'replies'} hidden`}
              </Text>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={`Load ${Math.min(THREAD_LOAD_OLDER_STEP, hiddenReplyCount)} earlier replies`}
                  onPress={handleLoadEarlierReplies}
                  style={({ pressed }) => ({
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: 5,
                    borderRadius: radius.full,
                    backgroundColor: pressed ? colors.accent : colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                    {`Load ${Math.min(THREAD_LOAD_OLDER_STEP, hiddenReplyCount)} earlier`}
                  </Text>
                </Pressable>
                {hiddenReplyCount > THREAD_LOAD_OLDER_STEP ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Load all replies"
                    onPress={handleLoadAllReplies}
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 5,
                      borderRadius: radius.full,
                      backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                      borderWidth: 1,
                      borderColor: colors.border,
                    })}
                  >
                    <Text
                      style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}
                    >
                      Load all
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            </View>
          ) : null}
        </View>
      </View>
    );
  }, [
    activeProjectSlug,
    agentProfilesById,
    caller?.agent_id,
    caller?.role,
    canSaveMemory,
    canWriteThread,
    colors.accent,
    colors.accentBorder,
    colors.accentSoft,
    colors.border,
    colors.surface,
    colors.surfaceRaised,
    colors.text,
    colors.textMuted,
    colors.textSecondary,
    colors.warning,
    colors.warningBorder,
    colors.warningSoft,
    copyText,
    findAgent,
    handleApplyFlowProposal,
    handleDryRunFlowProposal,
    handleInspectFlowRun,
    handleLoadAllReplies,
    handleLoadEarlierReplies,
    handleToggleArchivePress,
    handleTogglePin,
    hiddenReplyCount,
    humanMembersById,
    opMessage,
    replies.length,
    sendThreadTo,
    showToast,
    thread,
    threadSendToAgents,
    togglingArchive,
    unlinkedThreadApprovals,
  ]);

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Streamlined Header: Back + Expandable Fuzzy Search + 3-Dot Actions Menu */}
      <ThreadHeaderBar
        topInset={insets.top}
        thread={thread}
        connectionState={connectionState}
        isFollowing={isFollowing}
        togglingFollow={togglingFollow}
        copyingHandoff={copyingHandoff}
        canWrite={canWriteThread}
        canManageWakeMode={caller?.role === 'admin'}
        canDelete={canDeleteThread}
        updatingWakeMode={updatingWakeMode}
        togglingArchive={togglingArchive}
        deletingThread={deletingThread}
        getSearchCandidates={getSearchCandidates}
        searchVersion={replies.length}
        onBack={handleBack}
        onCopyHandoff={handleCopyHandoff}
        onToggleFollow={handleToggleFollowPress}
        onTogglePin={handleTogglePinPress}
        onToggleLock={handleToggleLockPress}
        onSetWakeMode={handleSetWakeModePress}
        onToggleArchive={handleToggleArchivePress}
        onDeleteThread={handleDeleteThreadPress}
        onScrollToTop={handleScrollToTop}
        onSelectSearchMatch={handleSelectSearchMatch}
      />

      {loading && !thread ? (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
          <BridgeLoader size="lg" framed label="Loading thread…" />
        </View>
      ) : error && !thread ? (
        <View
          style={{
            flex: 1,
            alignItems: 'center',
            justifyContent: 'center',
            padding: spacing.xl,
            gap: spacing.md,
          }}
        >
          <Text style={[typography.headline, { color: colors.danger }]}>{error}</Text>
          <Pressable
            onPress={() => void loadDetail()}
            style={{
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              borderRadius: radius.md,
              backgroundColor: colors.accent,
            }}
          >
            <Text style={[typography.headline, { color: colors.onAccent }]}>Retry</Text>
          </Pressable>
        </View>
      ) : thread ? (
        <>
          <PinnedMessagesBar
            messages={pinnedReplies}
            resolveName={resolveReplyName}
            onUnpin={(msg) => void handleTogglePinReply(msg)}
          />
          <View style={{ flex: 1, minHeight: 0, position: 'relative' }}>
            <FlatList
              ref={listRef}
              key={isNative ? `${thread.id}:inv` : `${thread.id}:web`}
              style={{ flex: 1, minHeight: 0 }}
              data={listData}
              inverted={isNative}
              keyExtractor={keyExtractor}
              renderItem={renderReply}
              ListHeaderComponent={isNative ? THREAD_INVERTED_BOTTOM_SPACER : threadHeader}
              ListFooterComponent={isNative ? threadHeader : THREAD_LIST_FOOTER}
              maintainVisibleContentPosition={
                isNative ? { minIndexForVisible: 0 } : undefined
              }
              onScroll={handleListScroll}
              onContentSizeChange={handleListContentSizeChange}
              onLayout={handleListLayout}
              onScrollBeginDrag={handleScrollBeginDrag}
              scrollEventThrottle={120}
              onScrollToIndexFailed={(info) => {
                const approxOffset = Math.max(0, info.averageItemLength * info.index);
                listRef.current?.scrollToOffset({ offset: approxOffset, animated: false });
                setTimeout(() => {
                  if (!isNative && jumpingToBottomRef.current) {
                    listRef.current?.scrollToEnd({ animated: false });
                    return;
                  }
                  if (pendingScrollIndexRef.current === info.index) {
                    if (!isNative && info.index >= visibleRepliesRef.current.length - 1) {
                      listRef.current?.scrollToEnd({ animated: true });
                    } else {
                      listRef.current?.scrollToIndex({
                        index: info.index,
                        animated: true,
                        viewPosition: isNative ? 0.5 : 0.25,
                      });
                    }
                  }
                }, 80);
              }}
              ListEmptyComponent={
                <View style={{ paddingVertical: spacing.md }}>
                  <Text style={[typography.subhead, { color: colors.textMuted }]}>
                    No replies yet. Start the discussion below.
                  </Text>
                </View>
              }
              keyboardShouldPersistTaps="handled"
              keyboardDismissMode={Platform.OS === 'ios' ? 'interactive' : 'on-drag'}
              initialNumToRender={10}
              maxToRenderPerBatch={6}
              windowSize={7}
              updateCellsBatchingPeriod={40}
              removeClippedSubviews={false}
              contentContainerStyle={listContentContainerStyle}
            />

            {/* Floating Live Typing Indicator Pill — 0px layout shift on FlatList */}
            <TypingIndicatorBar
              floating
              channel={`thread:${thread.id}`}
              projectSlug={thread.project_slug}
              agentsById={agentProfilesById}
            />

            {showJumpBottom && replies.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Jump to bottom"
                onPress={handleScrollToLatest}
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

          {/* Reply Composer — state isolated so keystrokes never re-render thread replies */}
          {!thread.locked ? (
            <>
              <IsolatedThreadComposer
                ref={composerRef}
                threadId={thread.id}
                bottomInset={0}
                onPosted={handleReplyPosted}
              />
              <KeyboardSpacer
                closedHeight={Platform.OS === 'web' ? 0 : Math.max(insets.bottom, spacing.sm)}
                backgroundColor={colors.surface}
              />
            </>
          ) : null}
        </>
      ) : null}
      <MemoryEditorModal
        visible={memoryDraftToSave !== null}
        projectSlug={
          memoryDraftToSave?.projectSlug ??
          resolveMemoryProjectSlug(thread?.project_slug, activeProjectSlug)
        }
        initialDraft={memoryDraftToSave?.draft ?? null}
        modalTitle="Save as Memory"
        onClose={() => setMemoryDraftToSave(null)}
      />
    </View>
  );
}
