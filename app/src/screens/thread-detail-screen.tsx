import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Keyboard,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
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
import { RichText } from '@/components/rich-text';
import { formatRelativeTime, formatSourceLabel } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ForumThread, Message } from '@/types/bridge';

export function ThreadDetailScreen({ threadId }: { threadId: string }) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { api, agents, threads, messages, postMessage, pinMessage, updateThread, showToast } =
    useBridgeStore();

  const [fetchedThread, setFetchedThread] = useState<ForumThread | null>(null);
  const [fetchedReplies, setFetchedReplies] = useState<Message[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [replyText, setReplyText] = useState('');
  const [sending, setSending] = useState(false);
  const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
  const [pinningSeq, setPinningSeq] = useState<number | null>(null);
  const [keyboardVisible, setKeyboardVisible] = useState(false);
  const composerRef = useRef<MentionComposerHandle>(null);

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

  const loadDetail = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const detail = await api.getThread(threadId);
      setFetchedThread(detail.thread);
      setFetchedReplies(detail.replies ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load thread');
    } finally {
      setLoading(false);
    }
  }, [api, threadId]);

  useEffect(() => {
    void loadDetail();
  }, [loadDetail]);

  const thread = useMemo(
    () => threads.find((t) => t.id === threadId) ?? fetchedThread,
    [threads, threadId, fetchedThread],
  );

  const replies = useMemo(() => {
    const channel = `thread:${threadId}`;
    const bySeq = new Map<number, Message>();
    for (const m of fetchedReplies) bySeq.set(m.seq, m);
    for (const m of messages) {
      if (m.channel === channel) bySeq.set(m.seq, m);
    }
    return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  }, [fetchedReplies, messages, threadId]);

  const findAgent = useCallback(
    (id: string) => agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()),
    [agents],
  );

  const resolveReplyName = useCallback(
    (msg: Message) => msg.author_display || findAgent(msg.author_id)?.display_name || msg.author_id,
    [findAgent],
  );

  const pinnedReplies = useMemo(
    () => replies.filter((r) => Boolean(r.pinned)),
    [replies],
  );

  const handleTogglePinReply = useCallback(
    async (msg: Message) => {
      if (pinningSeq !== null) return;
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
    [pinMessage, pinningSeq, showToast],
  );

  const handleQuoteReply = useCallback(
    (msg: Message) => {
      const name = resolveReplyName(msg);
      const quote = buildQuoteMarkdown(name, msg.body);
      setReplyText((prev) => (prev.trim() ? `${prev.trimEnd()}\n\n${quote}` : quote));
      requestAnimationFrame(() => composerRef.current?.focus());
    },
    [resolveReplyName],
  );

  const handleReplyToMessage = useCallback(
    (msg: Message) => {
      const name = resolveReplyName(msg);
      setReplyContext({
        seq: msg.seq,
        authorId: msg.author_id,
        displayName: name,
        excerpt: buildMessageExcerpt(msg.body, 110),
      });
      composerRef.current?.addMention(msg.author_id);
      requestAnimationFrame(() => composerRef.current?.focus());
    },
    [resolveReplyName],
  );

  const handleSendReply = async (composedBody: string) => {
    const body = composedBody.trim();
    if (!body || sending || !thread || thread.locked) return;
    setSending(true);
    try {
      const created = await postMessage(`thread:${thread.id}`, body, false);
      setFetchedReplies((prev) => [...prev, created]);
      setReplyText('');
      setReplyContext(null);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to send reply', 'danger');
    } finally {
      setSending(false);
    }
  };

  const handleTogglePin = async () => {
    if (!thread) return;
    try {
      const updated = await updateThread(thread.id, { pinned: !thread.pinned });
      setFetchedThread(updated);
      showToast(updated.pinned ? 'Thread pinned' : 'Thread unpinned', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not update thread', 'danger');
    }
  };

  const handleToggleLock = async () => {
    if (!thread) return;
    try {
      const updated = await updateThread(thread.id, { locked: !thread.locked });
      setFetchedThread(updated);
      showToast(updated.locked ? 'Thread locked' : 'Thread unlocked', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not update thread', 'danger');
    }
  };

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
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Back"
            onPress={() => router.back()}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: MIN_TOUCH_TARGET,
              paddingRight: spacing.sm,
            }}
          >
            <Icon name="chevron-left" size={20} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.accent }]}>Back</Text>
          </Pressable>

          {thread ? (
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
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
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', padding: spacing.xl, gap: spacing.md }}>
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
          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{
              padding: spacing.lg,
              paddingBottom: spacing.xxl,
              gap: spacing.lg,
              maxWidth: 820,
              width: '100%',
              alignSelf: 'center',
            }}
          >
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
                  name={findAgent(thread.author_id)?.display_name || thread.author_id}
                  agentId={thread.author_id}
                  avatarUrl={findAgent(thread.author_id)?.avatar_url}
                  size={24}
                />
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {`${findAgent(thread.author_id)?.display_name || thread.author_id} · ${formatRelativeTime(thread.created_at)}`}
                </Text>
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
              <RichText content={thread.body || 'No description provided.'} />
              <MessageActions
                pinned={thread.pinned}
                onQuote={() => {
                  const name = findAgent(thread.author_id)?.display_name || thread.author_id;
                  const quote = buildQuoteMarkdown(name, thread.body || thread.title);
                  setReplyText((prev) => (prev.trim() ? `${prev.trimEnd()}\n\n${quote}` : quote));
                  requestAnimationFrame(() => composerRef.current?.focus());
                }}
                onReply={() => {
                  const name = findAgent(thread.author_id)?.display_name || thread.author_id;
                  setReplyContext({
                    seq: 0,
                    authorId: thread.author_id,
                    displayName: name,
                    excerpt: buildMessageExcerpt(thread.body || thread.title, 110),
                  });
                  composerRef.current?.addMention(thread.author_id);
                  requestAnimationFrame(() => composerRef.current?.focus());
                }}
                onTogglePin={() => void handleTogglePin()}
              />
            </View>

            {/* Replies */}
            <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
              {`Replies (${replies.length})`}
            </Text>

            {replies.length === 0 ? (
              <Text style={[typography.subhead, { color: colors.textMuted }]}>
                No replies yet. Start the discussion below.
              </Text>
            ) : (
              <View style={{ gap: spacing.sm }}>
                {replies.map((reply) => {
                  const agent = findAgent(reply.author_id);
                  const displayName = reply.author_display || agent?.display_name || reply.author_id;
                  const isAdmin = reply.author_role === 'admin';
                  return (
                    <View
                      key={reply.seq}
                      style={{
                        backgroundColor: isAdmin ? colors.humanSoft : colors.surface,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        borderWidth: 1,
                        borderColor: isAdmin ? colors.humanBorder : colors.border,
                        padding: spacing.md,
                        gap: spacing.sm,
                      }}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flexWrap: 'wrap' }}>
                        <Avatar
                          name={displayName}
                          agentId={reply.author_id}
                          avatarUrl={agent?.avatar_url}
                          size={28}
                          isAdmin={isAdmin}
                        />
                        <Text style={[typography.headline, { color: colors.text }]}>
                          {displayName}
                        </Text>
                        {isAdmin ? <Badge label="Human" tone="accent" icon="shield" /> : null}
                        {reply.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {`${formatSourceLabel(reply.source)} · ${formatRelativeTime(reply.created_at)}`}
                        </Text>
                      </View>
                      <RichText content={reply.body} foldLong />
                      <MessageActions
                        pinned={Boolean(reply.pinned)}
                        pinBusy={pinningSeq === reply.seq}
                        onQuote={() => handleQuoteReply(reply)}
                        onReply={() => handleReplyToMessage(reply)}
                        onTogglePin={() => void handleTogglePinReply(reply)}
                      />
                    </View>
                  );
                })}
              </View>
            )}
          </ScrollView>

          {/* Reply Composer with @mention Autocomplete */}
          {!thread.locked ? (
            <MentionComposer
              ref={composerRef}
              value={replyText}
              onChangeText={setReplyText}
              onSend={handleSendReply}
              sending={sending}
              placeholder="Write a reply… (@all, @neon, @tuppence)"
              sendLabel="Post reply"
              sendVariant="icon"
              bottomInset={keyboardVisible ? 4 : Math.max(insets.bottom, spacing.sm)}
              replyContext={replyContext}
              onClearReply={() => setReplyContext(null)}
            />
          ) : null}
        </>
      ) : null}
    </KeyboardAvoidingView>
  );
}
