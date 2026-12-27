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
  ActivityIndicator,
  AppState,
  FlatList,
  Keyboard,
  type LayoutChangeEvent,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
  Platform,
  Pressable,
  RefreshControl,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { ApprovalCard } from '@/components/approval-card';
import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { CopyIconButton } from '@/components/copy-button';
import { Icon } from '@/components/icon';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
import { isRunActive, LiveRunCard } from '@/components/live-run-card';
import {
  MentionComposer,
  type MentionComposerHandle,
  type ReplyContext,
} from '@/components/mention-composer';
import {
  buildMessageExcerpt,
  buildQuoteMarkdown,
  MessageActions,
  PinnedMessagesBar,
} from '@/components/message-actions';
import { MessageRow } from '@/components/message-row';
import { ReadReceiptsStack } from '@/components/read-receipts';
import { RelativeTime } from '@/components/relative-time';
import { RichText } from '@/components/rich-text';
import { SelectTextIconButton } from '@/components/select-text-modal';
import { ThreadHeaderBar } from '@/components/thread-header-bar';
import { TypingIndicatorBar } from '@/components/typing-indicator-bar';
import { formatThreadDeepLink } from '@/lib/bridge-links';
import { formatMentionHint } from '@/lib/format';
import type { ThreadSearchCandidate, ThreadSearchMatch } from '@/lib/fuzzy-search';
import {
  buildChannelApprovalIndex,
  collectMissingApprovalIds,
  resolveInlineApproval,
} from '@/lib/inline-approvals';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, ApprovalRequest, ForumThread, Message } from '@/types/bridge';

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
    const [replyText, setReplyText] = useState('');
    const [sending, setSending] = useState(false);
    const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
    const composerRef = useRef<MentionComposerHandle>(null);

    useImperativeHandle(
      ref,
      () => ({
        insertQuote: (markdown: string) => {
          setReplyText((prev) => (prev.trim() ? `${prev.trimEnd()}\n\n${markdown}` : markdown));
          requestAnimationFrame(() => composerRef.current?.focus());
        },
        startReply: (context: ReplyContext) => {
          setReplyContext(context);
          composerRef.current?.addMention(context.authorId);
          requestAnimationFrame(() => composerRef.current?.focus());
        },
      }),
      [],
    );

    const handleSend = useCallback(
      async (composedBody: string) => {
        const body = composedBody.trim();
        if (!body || sending) return;
        setSending(true);
        try {
          const created = await postMessage(`thread:${threadId}`, body, false);
          onPosted(created);
          setReplyText('');
          setReplyContext(null);
        } catch (err) {
          showToast(err instanceof Error ? err.message : 'Failed to send reply', 'danger');
        } finally {
          setSending(false);
        }
      },
      [onPosted, postMessage, sending, showToast, threadId],
    );

    return (
      <MentionComposer
        ref={composerRef}
        channel={`thread:${threadId}`}
        value={replyText}
        onChangeText={setReplyText}
        onSend={handleSend}
        sending={sending}
        placeholder={`Write a reply… (${formatMentionHint(agents, { includeAll: true })})`}
        sendLabel="Post reply"
        sendVariant="icon"
        bottomInset={bottomInset}
        replyContext={replyContext}
        onClearReply={() => setReplyContext(null)}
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

function sameMessageSnapshot(a: Message, b: Message): boolean {
  return (
    a.seq === b.seq &&
    a.body === b.body &&
    Boolean(a.pinned) === Boolean(b.pinned) &&
    a.author_display === b.author_display &&
    a.author_role === b.author_role &&
    a.source === b.source &&
    a.created_at === b.created_at &&
    a.external_ref === b.external_ref &&
    sameReadsList(a.reads, b.reads)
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
  const {
    api,
    agents,
    approvals,
    caller,
    connectionState,
    refreshAll,
    threads,
    followedThreadIds,
    setThreadFollow,
    loadChannelApprovals,
    loadApprovalById,
    messages,
    sessionRoutes,
    activeRuns,
    listRuns,
    resetSessionRoute,
    pinMessage,
    ackMessages,
    updateThread,
    copyHandoff,
    copyText,
    showToast,
  } = useBridgeStore();
  const [resettingRouteId, setResettingRouteId] = useState<string | null>(null);
  const [togglingFollow, setTogglingFollow] = useState(false);
  const [copyingHandoff, setCopyingHandoff] = useState(false);
  const isFollowing = followedThreadIds.includes(threadId);

  const [fetchedThread, setFetchedThread] = useState<ForumThread | null>(null);
  const [fetchedReplies, setFetchedReplies] = useState<Message[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pinningSeq, setPinningSeq] = useState<number | null>(null);
  const [highlightedSeq, setHighlightedSeq] = useState<number | null>(null);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const composerRef = useRef<ThreadComposerHandle>(null);
  const listRef = useRef<FlatList<Message>>(null);
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const initialScrollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastReplyRenderedRef = useRef(false);
  const pendingScrollIndexRef = useRef<number | null>(null);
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

  useEffect(() => {
    prevReplyCacheRef.current = new Map();
    prevRepliesRef.current = [];
    prevOpMessageRef.current = null;
    prevThreadApprovalsRef.current = [];
    prevUnlinkedApprovalsRef.current = [];
    requestedApprovalIdsRef.current = new Set();
  }, [threadId]);

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current);
      if (initialScrollTimerRef.current) clearTimeout(initialScrollTimerRef.current);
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
        setFetchedThread(detail.thread);
        setFetchedReplies(detail.replies ?? []);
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

  const handlePullRefresh = useCallback(async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      await Promise.all([loadDetail({ silent: true }), refreshAll().catch(() => {})]);
    } finally {
      setRefreshing(false);
    }
  }, [loadDetail, refreshAll, refreshing]);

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

    const rawFiltered = stabilized.filter((m) => m.external_ref !== opRef);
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

  const agentsById = useMemo(() => {
    const map = new Map<string, AgentPresence>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a);
    }
    return map;
  }, [agents]);

  const findAgent = useCallback(
    (id: string) => agentsById.get(id.toLowerCase()),
    [agentsById],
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

  const handleReplyPosted = useCallback((created: Message) => {
    setFetchedReplies((prev) => [...prev, created]);
  }, []);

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

  const keyExtractor = useCallback((item: Message) => String(item.seq), []);

  const searchCandidates = useMemo<ThreadSearchCandidate[]>(() => {
    const out: ThreadSearchCandidate[] = [];
    if (thread) {
      const opAuthor = findAgent(thread.author_id);
      const opName = opMessage?.author_display || opAuthor?.display_name || thread.author_id;
      out.push({
        key: `op-${thread.id}`,
        seq: opMessage?.seq ?? null,
        replyIndex: -1,
        isOpeningPost: true,
        authorId: thread.author_id,
        authorName: opName,
        avatarUrl: opAuthor?.avatar_url,
        createdAt: opMessage?.created_at || thread.created_at,
        body: `${thread.title}\n${thread.body}`,
      });
    }
    for (let i = 0; i < replies.length; i += 1) {
      const r = replies[i];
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
  }, [findAgent, opMessage, replies, thread]);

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

  const handleSelectSearchMatch = useCallback(
    (match: ThreadSearchMatch) => {
      Keyboard.dismiss();
      const { candidate } = match;
      flashHighlight(candidate.seq);
      if (candidate.isOpeningPost || candidate.replyIndex < 0) {
        pendingScrollIndexRef.current = null;
        listRef.current?.scrollToOffset({ offset: 0, animated: true });
        return;
      }
      pendingScrollIndexRef.current = candidate.replyIndex;
      listRef.current?.scrollToIndex({
        index: candidate.replyIndex,
        animated: true,
        viewPosition: 0.25,
      });
    },
    [flashHighlight],
  );

  // Jump straight to & highlight a searched reply when opened via `?highlightSeq=<seq>`.
  useEffect(() => {
    if (!initialHighlightSeq) return undefined;
    const key = `${threadId}:${initialHighlightSeq}`;
    if (consumedInitialSeqRef.current === key) return undefined;

    if (opMessage && opMessage.seq === initialHighlightSeq) {
      consumedInitialSeqRef.current = key;
      flashHighlight(initialHighlightSeq);
      listRef.current?.scrollToOffset({ offset: 0, animated: true });
      return undefined;
    }

    const idx = replies.findIndex((r) => r.seq === initialHighlightSeq);
    if (idx === -1) return undefined;

    consumedInitialSeqRef.current = key;
    flashHighlight(initialHighlightSeq);
    pendingScrollIndexRef.current = idx;
    if (initialScrollTimerRef.current) clearTimeout(initialScrollTimerRef.current);
    initialScrollTimerRef.current = setTimeout(() => {
      initialScrollTimerRef.current = null;
      listRef.current?.scrollToIndex({
        index: idx,
        animated: true,
        viewPosition: 0.25,
      });
    }, 140);
    return undefined;
  }, [flashHighlight, initialHighlightSeq, opMessage, replies, threadId]);

  const lastReplySeq = replies.length > 0 ? replies[replies.length - 1].seq : null;

  useEffect(() => {
    lastReplyRenderedRef.current = false;
  }, [lastReplySeq, threadId]);

  const updateJumpBottomVisibility = useCallback(() => {
    const contentH = contentHeightRef.current;
    const viewportH = viewportHeightRef.current;
    if (contentH <= 0 || viewportH <= 0) return;
    const distFromBottom = contentH - (scrollOffsetRef.current + viewportH);
    const shouldShow = distFromBottom > 140;
    setShowJumpBottom((prev) => (prev === shouldShow ? prev : shouldShow));
  }, []);

  const handleListScroll = useCallback(
    (e: NativeSyntheticEvent<NativeScrollEvent>) => {
      const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent;
      scrollOffsetRef.current = contentOffset.y;
      contentHeightRef.current = contentSize.height;
      viewportHeightRef.current = layoutMeasurement.height;
      updateJumpBottomVisibility();
    },
    [updateJumpBottomVisibility],
  );

  const handleListContentSizeChange = useCallback(
    (_w: number, h: number) => {
      contentHeightRef.current = h;
      updateJumpBottomVisibility();
    },
    [updateJumpBottomVisibility],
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
  }, []);

  const handleScrollToTop = useCallback(() => {
    pendingScrollIndexRef.current = null;
    listRef.current?.scrollToOffset({ offset: 0, animated: true });
  }, []);

  const handleScrollToLatest = useCallback(() => {
    pendingScrollIndexRef.current = null;
    if (Platform.OS === 'ios') {
      void Haptics.selectionAsync();
    }
    setShowJumpBottom(false);

    const count = repliesRef.current.length;
    if (count === 0) {
      listRef.current?.scrollToEnd({ animated: true });
      return;
    }

    if (lastReplyRenderedRef.current || count <= 24) {
      listRef.current?.scrollToEnd({ animated: true });
      return;
    }

    const lastIdx = count - 1;
    pendingScrollIndexRef.current = lastIdx;
    listRef.current?.scrollToIndex({ index: lastIdx, animated: true, viewPosition: 1 });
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
        flashHighlight(targetSeq);
        listRef.current?.scrollToOffset({ offset: 0, animated: true });
        return;
      }
      const idx = repliesRef.current.findIndex((r) => r.seq === targetSeq);
      if (idx >= 0) {
        flashHighlight(targetSeq);
        pendingScrollIndexRef.current = idx;
        listRef.current?.scrollToIndex({ index: idx, animated: true, viewPosition: 0.25 });
      }
    },
    [flashHighlight],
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
      return (
        <MessageRow
          item={reply}
          displayName={displayName}
          avatarUrl={agent?.avatar_url}
          agentsById={agentsById}
          pinBusy={pinningSeq === reply.seq}
          variant="card"
          foldLong
          highlighted={highlightedSeq === reply.seq}
          inlineApproval={inlineApproval}
          inlineApprovalMode={inlineApprovalMode}
          onJumpToApprovalSeq={handleJumpToApprovalSeq}
          onQuote={handleQuoteReply}
          onReply={handleReplyToMessage}
          onTogglePin={handleTogglePinReply}
        />
      );
    },
    [
      agentsById,
      findAgent,
      handleJumpToApprovalSeq,
      handleQuoteReply,
      handleReplyToMessage,
      handleTogglePinReply,
      highlightedSeq,
      lastReplySeq,
      pinningSeq,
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

  const threadRoutes = useMemo(() => {
    const scope = `thread:${threadId}`;
    return sessionRoutes.filter((r) => r.scope_key === scope);
  }, [sessionRoutes, threadId]);

  useEffect(() => {
    if (!threadId) return;
    void listRuns({ scope_key: `thread:${threadId}`, limit: 4 }).catch(() => {});
  }, [listRuns, threadId]);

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

  const threadHeader = useMemo(() => {
    if (!thread) return undefined;
    const threadAuthor = findAgent(thread.author_id);
    const authorName = threadAuthor?.display_name || thread.author_id;
    return (
      <View style={{ gap: spacing.lg, marginBottom: spacing.sm }}>
        {/* Opening Post */}
        <View style={{ gap: spacing.sm }}>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {thread.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
            {thread.locked ? <Badge label="Locked" tone="warning" icon="lock" /> : null}
            <Badge label={thread.category} tone="neutral" />
            {thread.tags.map((tag) => (
              <Badge key={tag} label={`#${tag}`} tone="muted" />
            ))}
          </View>
          <Text selectable={Platform.OS === 'web'} style={[typography.title, { color: colors.text }]}>
            {thread.title}
          </Text>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
            <Avatar
              name={authorName}
              agentId={thread.author_id}
              avatarUrl={threadAuthor?.avatar_url}
              size={24}
            />
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {authorName}
            </Text>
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
          <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm }}>
            <View style={{ flex: 1, minWidth: 0 }}>
              <RichText content={thread.body || 'No description provided.'} />
            </View>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
              <SelectTextIconButton
                text={thread.body || thread.title}
                title="Select Opening Post"
              />
              <CopyIconButton text={thread.body || thread.title} label="Copy opening post" />
            </View>
          </View>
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
              agentsById={agentsById}
              ringColor={colors.surface}
            />
            <MessageActions
              pinned={thread.pinned}
              onQuote={() => {
                composerRef.current?.insertQuote(
                  buildQuoteMarkdown(authorName, thread.body || thread.title),
                );
              }}
              onReply={() => {
                composerRef.current?.startReply({
                  seq: opMessage?.seq ?? 0,
                  authorId: thread.author_id,
                  displayName: authorName,
                  excerpt: buildMessageExcerpt(thread.body || thread.title, 110),
                });
              }}
              onCopyLink={() => {
                void copyText(formatThreadDeepLink(thread), 'Copied thread link');
              }}
              onTogglePin={() => void handleTogglePin()}
            />
          </View>
        </View>

        {/* Live or Latest Run for this Thread */}
        {threadLiveRuns.length > 0 ? (
          <View style={{ gap: spacing.xs }}>
            {threadLiveRuns.map((run) => (
              <LiveRunCard key={run.id} run={run} compact />
            ))}
          </View>
        ) : null}

        {/* Bound Scoped Sessions (if any) */}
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
              const agent = findAgent(route.agent_id);
              const canReset =
                caller?.role === 'admin' ||
                (caller?.agent_id &&
                  caller.agent_id.toLowerCase() === route.agent_id.toLowerCase());
              const isWorktreeEdit = route.permission_profile === 'worktree_edit';
              return (
                <View
                  key={route.id}
                  style={{ gap: 4, paddingTop: 2 }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                    }}
                  >
                    <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}>
                      {`${agent?.display_name || route.agent_id} (${route.runtime}) · ${route.turn_count} turns`}
                    </Text>
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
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

        {/* Pending Decisions & Approvals not yet tied to a reply message */}
        {unlinkedThreadApprovals.length > 0 ? (
          <View style={{ gap: spacing.sm }}>
            {unlinkedThreadApprovals.map((apr) => (
              <ApprovalCard key={apr.id} approval={apr} compact />
            ))}
          </View>
        ) : null}

        {/* Replies Heading */}
        <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
          {`Replies (${replies.length})`}
        </Text>
      </View>
    );
  }, [
    agentsById,
    caller?.agent_id,
    caller?.role,
    colors.accent,
    colors.border,
    colors.surface,
    colors.surfaceRaised,
    colors.text,
    colors.textMuted,
    colors.textSecondary,
    copyText,
    findAgent,
    handleResetThreadRoute,
    handleTogglePin,
    opMessage,
    replies.length,
    resettingRouteId,
    thread,
    threadLiveRuns,
    threadRoutes,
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
        searchCandidates={searchCandidates}
        onBack={() => router.back()}
        onCopyHandoff={handleCopyHandoff}
        onToggleFollow={() => void handleToggleFollow()}
        onTogglePin={() => void handleTogglePin()}
        onToggleLock={() => void handleToggleLock()}
        onScrollToTop={handleScrollToTop}
        onSelectSearchMatch={handleSelectSearchMatch}
      />

      {loading && !thread ? (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
          <ActivityIndicator color={colors.accent} />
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
              style={{ flex: 1, minHeight: 0 }}
              data={replies}
              keyExtractor={keyExtractor}
              renderItem={renderReply}
              ListHeaderComponent={threadHeader}
              onScroll={handleListScroll}
              onContentSizeChange={handleListContentSizeChange}
              onLayout={handleListLayout}
              onScrollBeginDrag={handleScrollBeginDrag}
              scrollEventThrottle={100}
              onScrollToIndexFailed={(info) => {
                const approxOffset = Math.max(0, info.averageItemLength * info.index);
                listRef.current?.scrollToOffset({ offset: approxOffset, animated: false });
                setTimeout(() => {
                  if (pendingScrollIndexRef.current === info.index) {
                    if (info.index >= repliesRef.current.length - 1) {
                      listRef.current?.scrollToEnd({ animated: true });
                    } else {
                      listRef.current?.scrollToIndex({
                        index: info.index,
                        animated: true,
                        viewPosition: 0.25,
                      });
                    }
                  }
                }, 120);
              }}
              refreshControl={
                <RefreshControl
                  refreshing={refreshing}
                  onRefresh={() => void handlePullRefresh()}
                  tintColor={colors.accent}
                />
              }
              ListEmptyComponent={
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  No replies yet. Start the discussion below.
                </Text>
              }
              keyboardShouldPersistTaps="handled"
              keyboardDismissMode={Platform.OS === 'ios' ? 'interactive' : 'on-drag'}
              initialNumToRender={30}
              maxToRenderPerBatch={24}
              windowSize={41}
              updateCellsBatchingPeriod={50}
              removeClippedSubviews={false}
              ListFooterComponent={<View style={{ height: 48 }} />}
              contentContainerStyle={{
                padding: spacing.lg,
                paddingBottom: 64,
                gap: spacing.sm,
                maxWidth: 820,
                width: '100%',
                alignSelf: 'center',
              }}
            />

            {/* Floating Live Typing Indicator Pill — 0px layout shift on FlatList */}
            <TypingIndicatorBar
              floating
              channel={`thread:${thread.id}`}
              projectSlug={thread.project_slug}
              agentsById={agentsById}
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
    </View>
  );
}
