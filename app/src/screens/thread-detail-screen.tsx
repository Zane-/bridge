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
  KeyboardAvoidingView,
  Platform,
  Pressable,
  RefreshControl,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { CopyIconButton } from '@/components/copy-button';
import { Icon } from '@/components/icon';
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
import { TypingIndicatorBar } from '@/components/typing-indicator-bar';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, ForumThread, Message } from '@/types/bridge';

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
    const { postMessage, showToast } = useBridgeStore();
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
        placeholder="Write a reply… (@all, @neon, @tuppence)"
        sendLabel="Post reply"
        sendVariant="icon"
        bottomInset={bottomInset}
        replyContext={replyContext}
        onClearReply={() => setReplyContext(null)}
      />
    );
  }),
);

export function ThreadDetailScreen({ threadId }: { threadId: string }) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const {
    api,
    agents,
    caller,
    connectionState,
    refreshAll,
    threads,
    followedThreadIds,
    setThreadFollow,
    messages,
    sessionRoutes,
    resetSessionRoute,
    pinMessage,
    ackMessages,
    updateThread,
    copyHandoff,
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
  const [keyboardVisible, setKeyboardVisible] = useState(false);
  const composerRef = useRef<ThreadComposerHandle>(null);
  const pinningSeqRef = useRef<number | null>(null);
  pinningSeqRef.current = pinningSeq;
  const prevConnectionRef = useRef(connectionState);

  useEffect(() => {
    const showEv = Platform.OS === 'ios' ? 'keyboardWillShow' : 'keyboardDidShow';
    const hideEv = Platform.OS === 'ios' ? 'keyboardWillHide' : 'keyboardDidHide';
    const subShow = Keyboard.addListener(showEv, () => setKeyboardVisible(true));
    const subHide = Keyboard.addListener(hideEv, () => setKeyboardVisible(false));
    return () => {
      subShow.remove();
      subHide.remove();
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
    const op = sorted.find((m) => m.external_ref === opRef) ?? null;
    const filtered = sorted.filter((m) => m.external_ref !== opRef);
    return { opMessage: op, replies: filtered };
  }, [fetchedReplies, messages, threadId]);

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

  const renderReply = useCallback(
    ({ item: reply }: { item: Message }) => {
      const agent = findAgent(reply.author_id);
      const displayName = reply.author_display || agent?.display_name || reply.author_id;
      return (
        <MessageRow
          item={reply}
          displayName={displayName}
          avatarUrl={agent?.avatar_url}
          agentsById={agentsById}
          pinBusy={pinningSeq === reply.seq}
          variant="card"
          foldLong
          onQuote={handleQuoteReply}
          onReply={handleReplyToMessage}
          onTogglePin={handleTogglePinReply}
        />
      );
    },
    [agentsById, findAgent, handleQuoteReply, handleReplyToMessage, handleTogglePinReply, pinningSeq],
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
          <Text selectable style={[typography.title, { color: colors.text }]}>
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
            <CopyIconButton text={thread.body || thread.title} label="Copy opening post" />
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
              onTogglePin={() => void handleTogglePin()}
            />
          </View>
        </View>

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
                        selectable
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
    findAgent,
    handleResetThreadRoute,
    handleTogglePin,
    opMessage,
    replies.length,
    resettingRouteId,
    thread,
    threadRoutes,
  ]);

  return (
    <KeyboardAvoidingView
      behavior={Platform.OS === 'ios' ? 'padding' : undefined}
      style={{ flex: 1, backgroundColor: colors.canvas }}
    >
      {/* Header */}
      <View
        style={{
          paddingTop: insets.top,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        <View
          style={{
            minHeight: 54,
            paddingHorizontal: spacing.md,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Back"
              onPress={() => router.back()}
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: MIN_TOUCH_TARGET,
                paddingRight: spacing.xs,
              }}
            >
              <Icon name="chevron-left" size={20} color={colors.accent} />
              <Text style={[typography.headline, { color: colors.accent }]}>Back</Text>
            </Pressable>
            {connectionState !== 'live' ? (
              <Badge
                label={connectionState === 'reconnecting' ? 'Syncing…' : 'Offline'}
                tone={connectionState === 'reconnecting' ? 'warning' : 'danger'}
              />
            ) : null}
          </View>

          {thread ? (
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Copy portable handoff"
                disabled={copyingHandoff}
                onPress={() => {
                  if (copyingHandoff) return;
                  setCopyingHandoff(true);
                  void copyHandoff({ thread_id: thread.id }).finally(() =>
                    setCopyingHandoff(false),
                  );
                }}
                style={{
                  minHeight: 36,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  opacity: copyingHandoff ? 0.55 : 1,
                }}
              >
                <Icon name="clipboard" size={14} color={colors.textSecondary} />
                <Text style={[typography.caption, { color: colors.textSecondary }]}>Handoff</Text>
              </Pressable>

              <Pressable
                accessibilityRole="button"
                accessibilityLabel={isFollowing ? 'Unfollow thread' : 'Follow thread'}
                disabled={togglingFollow}
                onPress={() => void handleToggleFollow()}
                style={{
                  minHeight: 36,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: isFollowing ? colors.accentSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: isFollowing ? colors.accentBorder : colors.border,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  opacity: togglingFollow ? 0.55 : 1,
                }}
              >
                <Icon
                  name="bell"
                  size={14}
                  color={isFollowing ? colors.accent : colors.textSecondary}
                  filled={isFollowing}
                />
                <Text
                  style={[
                    typography.caption,
                    { color: isFollowing ? colors.accent : colors.textSecondary },
                  ]}
                >
                  {isFollowing ? 'Following' : 'Follow'}
                </Text>
              </Pressable>

              <Pressable
                accessibilityRole="button"
                accessibilityLabel={thread.pinned ? 'Unpin thread' : 'Pin thread'}
                onPress={() => void handleTogglePin()}
                style={{
                  minHeight: 36,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: thread.pinned ? colors.accentSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: thread.pinned ? colors.accentBorder : colors.border,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                }}
              >
                <Icon
                  name="pin"
                  size={14}
                  color={thread.pinned ? colors.accent : colors.textSecondary}
                />
                <Text
                  style={[
                    typography.caption,
                    { color: thread.pinned ? colors.accent : colors.textSecondary },
                  ]}
                >
                  {thread.pinned ? 'Pinned' : 'Pin'}
                </Text>
              </Pressable>

              <Pressable
                accessibilityRole="button"
                accessibilityLabel={thread.locked ? 'Unlock thread' : 'Lock thread'}
                onPress={() => void handleToggleLock()}
                style={{
                  minHeight: 36,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: thread.locked ? colors.warningSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: thread.locked ? colors.warningBorder : colors.border,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                }}
              >
                <Icon
                  name="lock"
                  size={14}
                  color={thread.locked ? colors.warning : colors.textSecondary}
                />
                <Text
                  style={[
                    typography.caption,
                    { color: thread.locked ? colors.warning : colors.textSecondary },
                  ]}
                >
                  {thread.locked ? 'Locked' : 'Lock'}
                </Text>
              </Pressable>
            </View>
          ) : null}
        </View>
      </View>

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
          <FlatList
            style={{ flex: 1, minHeight: 0 }}
            data={replies}
            keyExtractor={keyExtractor}
            renderItem={renderReply}
            ListHeaderComponent={threadHeader}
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
            initialNumToRender={12}
            maxToRenderPerBatch={8}
            windowSize={7}
            updateCellsBatchingPeriod={50}
            removeClippedSubviews={Platform.OS !== 'web'}
            contentContainerStyle={{
              padding: spacing.lg,
              paddingBottom: spacing.xxl,
              gap: spacing.sm,
              maxWidth: 820,
              width: '100%',
              alignSelf: 'center',
            }}
          />

          {/* Live Typing Indicator Bar */}
          <TypingIndicatorBar
            channel={`thread:${thread.id}`}
            projectSlug={thread.project_slug}
            agentsById={agentsById}
          />

          {/* Reply Composer — state isolated so keystrokes never re-render thread replies */}
          {!thread.locked ? (
            <IsolatedThreadComposer
              ref={composerRef}
              threadId={thread.id}
              bottomInset={keyboardVisible ? 4 : Math.max(insets.bottom, spacing.sm)}
              onPosted={handleReplyPosted}
            />
          ) : null}
        </>
      ) : null}
    </KeyboardAvoidingView>
  );
}
