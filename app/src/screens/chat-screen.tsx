import { useFocusEffect, usePathname, useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator,
  FlatList,
  Keyboard,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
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
import {
  DESKTOP_BREAKPOINT,
  MIN_TOUCH_TARGET,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';
import type { ForumThread, Message } from '@/types/bridge';

const DEFAULT_CHANNELS = ['general', 'reviews', 'merges'];
const FORUM_CATEGORIES: { key: string; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'general', label: 'General' },
  { key: 'architecture', label: 'Architecture' },
  { key: 'rfcs', label: 'RFCs' },
  { key: 'incidents', label: 'Incidents' },
];

export function ChatScreen() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const pathname = usePathname();
  const [keyboardVisible, setKeyboardVisible] = useState(false);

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

  // On iOS NativeTabs, the floating Liquid Glass tab bar sits ~58pt above the home indicator.
  // Reserve full clearance when the keyboard is closed so the composer can NEVER slip underneath,
  // and collapse it smoothly when the keyboard opens.
  const channelComposerBottomInset =
    Platform.OS === 'ios'
      ? keyboardVisible
        ? 4
        : Math.max(insets.bottom, 34) + 60
      : 0;

  const {
    agents,
    messages,
    threads,
    activeProjectSlug,
    activeChannel,
    unreadByChannel,
    setActiveChannel,
    setViewingChatTab,
    postMessage,
    pinMessage,
    showToast,
  } = useBridgeStore();

  const [mode, setMode] = useState<'channels' | 'forum'>('channels');
  const [composerText, setComposerText] = useState('');
  const [sending, setSending] = useState(false);
  const [channelReply, setChannelReply] = useState<ReplyContext | null>(null);
  const [pinningSeq, setPinningSeq] = useState<number | null>(null);

  // Forum state
  const [forumCategory, setForumCategory] = useState('all');
  const [selectedThreadId, setSelectedThreadId] = useState<string | null>(null);
  const [replyText, setReplyText] = useState('');
  const [sendingReply, setSendingReply] = useState(false);
  const [threadReplyContext, setThreadReplyContext] = useState<ReplyContext | null>(null);

  const channelComposerRef = useRef<MentionComposerHandle>(null);
  const threadComposerRef = useRef<MentionComposerHandle>(null);
  const listRef = useRef<FlatList<Message>>(null);
  const lastScrolledKeyRef = useRef<string>('');
  const shouldPinToBottomRef = useRef<boolean>(true);
  const pinLockUntilRef = useRef<number>(0);

  useFocusEffect(
    useCallback(() => {
      setViewingChatTab(true);
      return () => {
        setViewingChatTab(false);
      };
    }, [setViewingChatTab]),
  );

  useEffect(() => {
    const isChatPath = pathname === '/chat' || pathname.startsWith('/chat/');
    if (isChatPath) {
      setViewingChatTab(true);
      return () => setViewingChatTab(false);
    }
    return undefined;
  }, [pathname, setViewingChatTab]);

  const channels = useMemo(() => {
    const set = new Set<string>(DEFAULT_CHANNELS);
    for (const msg of messages) {
      if (
        (!activeProjectSlug || msg.project_slug === activeProjectSlug) &&
        msg.channel &&
        !msg.channel.startsWith('item:') &&
        !msg.channel.startsWith('thread:')
      ) {
        set.add(msg.channel);
      }
    }
    return Array.from(set);
  }, [messages, activeProjectSlug]);

  const channelMessages = useMemo(() => {
    return messages.filter(
      (m) =>
        (!activeProjectSlug || m.project_slug === activeProjectSlug) &&
        m.channel === activeChannel,
    );
  }, [messages, activeProjectSlug, activeChannel]);

  const pinnedChannelMessages = useMemo(
    () => channelMessages.filter((m) => Boolean(m.pinned)),
    [channelMessages],
  );

  const scrollToLatest = useCallback((animated: boolean) => {
    requestAnimationFrame(() => {
      listRef.current?.scrollToEnd({ animated });
    });
  }, []);

  // Auto-scroll to latest (bottom) message on initial load, channel switch,
  // returning from Forum -> Channels, or incoming messages.
  useEffect(() => {
    if (mode !== 'channels') {
      lastScrolledKeyRef.current = '';
      shouldPinToBottomRef.current = true;
      return undefined;
    }
    if (channelMessages.length === 0) return undefined;
    const channelKey = `${activeProjectSlug}:${activeChannel}`;
    const lastSeq = channelMessages[channelMessages.length - 1]?.seq ?? 0;
    const scrollKey = `${channelKey}:${lastSeq}`;
    if (lastScrolledKeyRef.current === scrollKey) return undefined;

    const switchedChannel = !lastScrolledKeyRef.current.startsWith(`${channelKey}:`);
    lastScrolledKeyRef.current = scrollKey;
    if (switchedChannel || shouldPinToBottomRef.current) {
      shouldPinToBottomRef.current = true;
      pinLockUntilRef.current = Date.now() + 320;
      scrollToLatest(!switchedChannel);
      const t1 = setTimeout(() => scrollToLatest(false), 120);
      const t2 = setTimeout(() => scrollToLatest(false), 260);
      return () => {
        clearTimeout(t1);
        clearTimeout(t2);
      };
    }
    return undefined;
  }, [mode, activeProjectSlug, activeChannel, channelMessages, scrollToLatest]);

  const filteredThreads = useMemo(() => {
    return threads
      .filter((t) => {
        if (activeProjectSlug && t.project_slug !== activeProjectSlug) return false;
        if (forumCategory !== 'all' && t.category.toLowerCase() !== forumCategory) return false;
        return true;
      })
      .sort((a, b) => {
        if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
        return (b.last_activity_at || b.created_at).localeCompare(
          a.last_activity_at || a.created_at,
        );
      });
  }, [threads, activeProjectSlug, forumCategory]);

  const activeDesktopThread: ForumThread | null = useMemo(() => {
    if (!isDesktop) return null;
    if (selectedThreadId) {
      return filteredThreads.find((t) => t.id === selectedThreadId) ?? filteredThreads[0] ?? null;
    }
    return filteredThreads[0] ?? null;
  }, [filteredThreads, isDesktop, selectedThreadId]);

  const desktopThreadReplies = useMemo(() => {
    if (!activeDesktopThread) return [];
    const targetCh = `thread:${activeDesktopThread.id}`;
    return messages.filter((m) => m.channel === targetCh);
  }, [activeDesktopThread, messages]);

  const pinnedDesktopReplies = useMemo(
    () => desktopThreadReplies.filter((m) => Boolean(m.pinned)),
    [desktopThreadReplies],
  );

  const findAgent = useCallback(
    (id: string) => agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()),
    [agents],
  );

  const resolveMessageAuthorName = useCallback(
    (msg: Message) => {
      const agent = findAgent(msg.author_id);
      return msg.author_display || agent?.display_name || msg.author_id;
    },
    [findAgent],
  );

  const handleTogglePinMessage = useCallback(
    async (msg: Message) => {
      if (pinningSeq !== null) return;
      setPinningSeq(msg.seq);
      try {
        await pinMessage(msg.seq, !msg.pinned);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not update pin', 'danger');
      } finally {
        setPinningSeq(null);
      }
    },
    [pinMessage, pinningSeq, showToast],
  );

  const handleQuoteChannelMessage = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      const quote = buildQuoteMarkdown(name, msg.body);
      setComposerText((prev) => (prev.trim() ? `${prev.trimEnd()}\n\n${quote}` : quote));
      requestAnimationFrame(() => channelComposerRef.current?.focus());
    },
    [resolveMessageAuthorName],
  );

  const handleReplyChannelMessage = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      setChannelReply({
        seq: msg.seq,
        authorId: msg.author_id,
        displayName: name,
        excerpt: buildMessageExcerpt(msg.body, 110),
      });
      channelComposerRef.current?.addMention(msg.author_id);
      requestAnimationFrame(() => channelComposerRef.current?.focus());
    },
    [resolveMessageAuthorName],
  );

  const handleQuoteDesktopReply = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      const quote = buildQuoteMarkdown(name, msg.body);
      setReplyText((prev) => (prev.trim() ? `${prev.trimEnd()}\n\n${quote}` : quote));
      requestAnimationFrame(() => threadComposerRef.current?.focus());
    },
    [resolveMessageAuthorName],
  );

  const handleReplyDesktopReply = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      setThreadReplyContext({
        seq: msg.seq,
        authorId: msg.author_id,
        displayName: name,
        excerpt: buildMessageExcerpt(msg.body, 110),
      });
      threadComposerRef.current?.addMention(msg.author_id);
      requestAnimationFrame(() => threadComposerRef.current?.focus());
    },
    [resolveMessageAuthorName],
  );

  const handleSendMessage = async (composedBody: string) => {
    const body = composedBody.trim();
    if (!body || sending) return;
    setSending(true);
    try {
      await postMessage(activeChannel, body, false);
      setComposerText('');
      setChannelReply(null);
      setTimeout(() => {
        listRef.current?.scrollToEnd({ animated: true });
      }, 80);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to send message', 'danger');
    } finally {
      setSending(false);
    }
  };

  const handleSendDesktopReply = async (composedBody: string) => {
    if (!activeDesktopThread) return;
    const body = composedBody.trim();
    if (!body || sendingReply) return;
    setSendingReply(true);
    try {
      await postMessage(`thread:${activeDesktopThread.id}`, body, false);
      setReplyText('');
      setThreadReplyContext(null);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to post reply', 'danger');
    } finally {
      setSendingReply(false);
    }
  };

  const renderMessageRow = useCallback(
    ({ item }: { item: Message }) => {
      const agent = findAgent(item.author_id);
      const displayName = item.author_display || agent?.display_name || item.author_id;
      const isVerifiedAdmin = item.author_role === 'admin';
      const isVerifiedAgent = item.author_role === 'agent';

      return (
        <View
          style={{
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.md,
            backgroundColor: isVerifiedAdmin ? colors.humanSoft : 'transparent',
            borderLeftWidth: isVerifiedAdmin ? 3 : 0,
            borderLeftColor: isVerifiedAdmin ? colors.accent : 'transparent',
            borderBottomWidth: 1,
            borderBottomColor: colors.borderSubtle,
            flexDirection: 'row',
            alignItems: 'flex-start',
            gap: spacing.md,
          }}
        >
          <Avatar
            name={displayName}
            agentId={item.author_id}
            avatarUrl={agent?.avatar_url}
            size={36}
            online={agent?.online}
            isAdmin={isVerifiedAdmin}
          />
          <View style={{ flex: 1, minWidth: 0, gap: spacing.xs }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                flexWrap: 'wrap',
                gap: spacing.xs,
              }}
            >
              <Text style={[typography.headline, { color: colors.text }]}>{displayName}</Text>
              {isVerifiedAdmin ? (
                <Badge label="Human" tone="accent" icon="shield" />
              ) : isVerifiedAgent ? (
                <Badge label="Agent" tone="muted" />
              ) : null}
              {item.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {formatSourceLabel(item.source)}
              </Text>
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {`· ${formatRelativeTime(item.created_at)}`}
              </Text>
            </View>

            <RichText content={item.body} foldLong />

            <MessageActions
              pinned={Boolean(item.pinned)}
              pinBusy={pinningSeq === item.seq}
              onQuote={() => handleQuoteChannelMessage(item)}
              onReply={() => handleReplyChannelMessage(item)}
              onTogglePin={() => void handleTogglePinMessage(item)}
            />
          </View>
        </View>
      );
    },
    [
      colors,
      findAgent,
      handleQuoteChannelMessage,
      handleReplyChannelMessage,
      handleTogglePinMessage,
      pinningSeq,
    ],
  );

  const totalChannelUnread = useMemo(
    () => Object.values(unreadByChannel).reduce((a, b) => a + b, 0),
    [unreadByChannel],
  );

  return (
    <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.canvas }}>
      {/* Top Segmented Control: Channels | Forum */}
      <View
        style={{
          paddingHorizontal: spacing.lg,
          paddingVertical: spacing.sm,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.md,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            backgroundColor: colors.surfaceMuted,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            padding: 3,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            flex: isDesktop ? undefined : 1,
            minWidth: isDesktop ? 260 : undefined,
          }}
        >
          {(['channels', 'forum'] as const).map((tab) => {
            const active = mode === tab;
            const label =
              tab === 'channels'
                ? totalChannelUnread > 0
                  ? `Channels (${totalChannelUnread})`
                  : 'Channels'
                : `Forum (${filteredThreads.length})`;
            return (
              <Pressable
                key={tab}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                onPress={() => {
                  if (tab === 'channels' && mode !== 'channels') {
                    lastScrolledKeyRef.current = '';
                    shouldPinToBottomRef.current = true;
                    pinLockUntilRef.current = Date.now() + 320;
                  }
                  setMode(tab);
                }}
                style={{
                  flex: 1,
                  minHeight: 36,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  backgroundColor: active ? colors.surface : 'transparent',
                  alignItems: 'center',
                  justifyContent: 'center',
                  paddingHorizontal: spacing.md,
                }}
              >
                <Text
                  style={[
                    typography.subhead,
                    {
                      color: active ? colors.text : colors.textMuted,
                      fontWeight: active ? '600' : '500',
                    },
                  ]}
                >
                  {label}
                </Text>
              </Pressable>
            );
          })}
        </View>

        {mode === 'forum' ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Create new thread"
            onPress={() => router.push('/new-thread')}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              minHeight: 38,
              paddingHorizontal: spacing.md,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.accent,
              opacity: pressed ? 0.82 : 1,
            })}
          >
            <Icon name="plus" size={16} color={colors.onAccent} />
            <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '600' }]}>
              New Thread
            </Text>
          </Pressable>
        ) : null}
      </View>

      {mode === 'channels' ? (
        <KeyboardAvoidingView
          behavior={Platform.OS === 'ios' ? 'padding' : undefined}
          keyboardVerticalOffset={Platform.OS === 'ios' ? insets.top + 54 : 0}
          style={{ flex: 1, minHeight: 0 }}
        >
          {/* Channel Switcher Pills */}
          <View
            style={{
              backgroundColor: colors.surfaceMuted,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
            }}
          >
            <ScrollView
              horizontal
              showsHorizontalScrollIndicator={false}
              contentContainerStyle={{
                paddingHorizontal: spacing.lg,
                paddingRight: 20,
                paddingVertical: spacing.sm,
                gap: spacing.sm,
              }}
            >
              {channels.map((ch) => {
                const selected = ch === activeChannel;
                const unread = unreadByChannel[ch] ?? 0;
                return (
                  <Pressable
                    key={ch}
                    accessibilityRole="button"
                    accessibilityState={{ selected }}
                    onPress={() => setActiveChannel(ch)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      minHeight: 34,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.full,
                      backgroundColor: selected ? colors.accentSoft : colors.surface,
                      borderWidth: 1,
                      borderColor: selected ? colors.accentBorder : colors.border,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text
                      style={[
                        typography.subhead,
                        {
                          color: selected ? colors.accent : colors.textSecondary,
                          fontWeight: selected ? '600' : '500',
                        },
                      ]}
                    >
                      {`#${ch}`}
                    </Text>
                    {unread > 0 ? (
                      <View
                        style={{
                          minWidth: 18,
                          height: 18,
                          borderRadius: 9,
                          backgroundColor: colors.accent,
                          alignItems: 'center',
                          justifyContent: 'center',
                          paddingHorizontal: 5,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.onAccent, fontSize: 11, fontWeight: '700' },
                          ]}
                        >
                          {unread}
                        </Text>
                      </View>
                    ) : null}
                  </Pressable>
                );
              })}
            </ScrollView>
          </View>

          {/* Pinned Messages Strip */}
          <PinnedMessagesBar
            messages={pinnedChannelMessages}
            resolveName={resolveMessageAuthorName}
            onUnpin={(msg) => void handleTogglePinMessage(msg)}
          />

          {/* Message Stream */}
          <FlatList
            ref={listRef}
            style={{ flex: 1, minHeight: 0 }}
            data={channelMessages}
            keyExtractor={(item) => String(item.seq)}
            renderItem={renderMessageRow}
            keyboardShouldPersistTaps="handled"
            onContentSizeChange={() => {
              if (shouldPinToBottomRef.current && channelMessages.length > 0) {
                listRef.current?.scrollToEnd({ animated: false });
              }
            }}
            onScroll={(e) => {
              if (Date.now() < pinLockUntilRef.current) return;
              const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent;
              const distanceFromBottom =
                contentSize.height - (contentOffset.y + layoutMeasurement.height);
              shouldPinToBottomRef.current = distanceFromBottom < 120;
            }}
            scrollEventThrottle={100}
            contentContainerStyle={{
              flexGrow: 1,
              paddingBottom: 24,
            }}
            ListFooterComponent={
              channelMessages.length > 0 ? <View style={{ height: 48 }} /> : undefined
            }
            ListEmptyComponent={
              <View style={{ padding: spacing.xxl, alignItems: 'center', gap: spacing.sm }}>
                <Icon name="hash" size={28} color={colors.textMuted} />
                <Text style={[typography.headline, { color: colors.text }]}>
                  {`#${activeChannel} is quiet`}
                </Text>
                <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
                  Send a message or @mention an agent to wake them immediately.
                </Text>
              </View>
            }
          />

          {/* Bottom Composer with @mention Autocomplete, Smart Chips & Attachments */}
          <MentionComposer
            ref={channelComposerRef}
            value={composerText}
            onChangeText={setComposerText}
            onSend={handleSendMessage}
            sending={sending}
            placeholder={`Message #${activeChannel} (@all, @neon, @tuppence, #PR)…`}
            sendLabel="Send message"
            sendVariant="icon"
            bottomInset={channelComposerBottomInset}
            replyContext={channelReply}
            onClearReply={() => setChannelReply(null)}
          />
        </KeyboardAvoidingView>
      ) : (
        /* Forum View */
        <View style={{ flex: 1 }}>
          {/* Category Filter Pills */}
          <View
            style={{
              backgroundColor: colors.surfaceMuted,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
            }}
          >
            <ScrollView
              horizontal
              showsHorizontalScrollIndicator={false}
              contentContainerStyle={{
                paddingHorizontal: spacing.lg,
                paddingRight: 20,
                paddingVertical: spacing.sm,
                gap: spacing.sm,
              }}
            >
              {FORUM_CATEGORIES.map((cat) => {
                const selected = cat.key === forumCategory;
                return (
                  <Pressable
                    key={cat.key}
                    accessibilityRole="button"
                    onPress={() => setForumCategory(cat.key)}
                    style={({ pressed }) => ({
                      minHeight: 34,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.full,
                      justifyContent: 'center',
                      flexShrink: 0,
                      backgroundColor: selected ? colors.accentSoft : colors.surface,
                      borderWidth: 1,
                      borderColor: selected ? colors.accentBorder : colors.border,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: selected ? colors.accent : colors.textSecondary,
                          fontWeight: '600',
                        },
                      ]}
                    >
                      {cat.label}
                    </Text>
                  </Pressable>
                );
              })}
            </ScrollView>
          </View>

          <View style={{ flex: 1, flexDirection: isDesktop ? 'row' : 'column' }}>
            {/* Thread List */}
            <ScrollView
              style={{
                flex: isDesktop ? 0 : 1,
                width: isDesktop ? 370 : '100%',
                borderRightWidth: isDesktop ? 1 : 0,
                borderRightColor: colors.border,
              }}
              contentContainerStyle={{ padding: spacing.lg, gap: spacing.sm, paddingBottom: spacing.xxl }}
            >
              {filteredThreads.length === 0 ? (
                <View style={{ padding: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
                  <Icon name="message" size={28} color={colors.textMuted} />
                  <Text style={[typography.headline, { color: colors.text }]}>No threads yet</Text>
                  <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
                    Start an RFC or architecture thread for your agents and team.
                  </Text>
                </View>
              ) : (
                filteredThreads.map((thread) => {
                  const author = findAgent(thread.author_id);
                  const selectedDesktop = isDesktop && activeDesktopThread?.id === thread.id;
                  return (
                    <Pressable
                      key={thread.id}
                      accessibilityRole="button"
                      onPress={() => {
                        if (isDesktop) {
                          setSelectedThreadId(thread.id);
                        } else {
                          router.push(`/thread/${encodeURIComponent(thread.id)}`);
                        }
                      }}
                      style={({ pressed }) => ({
                        backgroundColor: selectedDesktop ? colors.surfaceRaised : colors.surface,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        borderWidth: 1,
                        borderColor: selectedDesktop ? colors.accentBorder : colors.border,
                        padding: spacing.md,
                        gap: spacing.sm,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs }}>
                        {thread.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
                        {thread.locked ? <Badge label="Locked" tone="muted" icon="lock" /> : null}
                        <Badge label={thread.category} tone="neutral" />
                        {thread.tags.slice(0, 3).map((tag) => (
                          <Badge key={tag} label={`#${tag}`} tone="muted" />
                        ))}
                      </View>

                      <Text numberOfLines={2} style={[typography.headline, { color: colors.text }]}>
                        {thread.title}
                      </Text>

                      <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
                          <Avatar
                            name={author?.display_name || thread.author_id}
                            agentId={thread.author_id}
                            avatarUrl={author?.avatar_url}
                            size={22}
                          />
                          <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary }]}>
                            {author?.display_name || thread.author_id}
                          </Text>
                          <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                            {`· ${formatRelativeTime(thread.last_activity_at)}`}
                          </Text>
                        </View>

                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
                          <Icon name="message" size={13} color={colors.textMuted} />
                          <Text style={[typography.caption, typography.tabular, { color: colors.textSecondary }]}>
                            {thread.reply_count}
                          </Text>
                        </View>
                      </View>
                    </Pressable>
                  );
                })
              )}
            </ScrollView>

            {/* Desktop Split Thread Detail Pane */}
            {isDesktop ? (
              <View style={{ flex: 1, backgroundColor: colors.canvas }}>
                {activeDesktopThread ? (
                  <View style={{ flex: 1 }}>
                    <PinnedMessagesBar
                      messages={pinnedDesktopReplies}
                      resolveName={resolveMessageAuthorName}
                      onUnpin={(msg) => void handleTogglePinMessage(msg)}
                    />
                    <ScrollView
                      contentContainerStyle={{
                        padding: spacing.xl,
                        gap: spacing.lg,
                        maxWidth: 820,
                      }}
                    >
                      <View style={{ gap: spacing.sm }}>
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                          {activeDesktopThread.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
                          {activeDesktopThread.locked ? <Badge label="Locked" tone="muted" icon="lock" /> : null}
                          <Badge label={activeDesktopThread.category} tone="neutral" />
                          {activeDesktopThread.tags.map((t) => (
                            <Badge key={t} label={`#${t}`} tone="muted" />
                          ))}
                        </View>
                        <Text style={[typography.title, { color: colors.text }]}>
                          {activeDesktopThread.title}
                        </Text>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {`Started by ${activeDesktopThread.author_id} · ${formatRelativeTime(activeDesktopThread.created_at)}`}
                        </Text>
                      </View>

                      <View
                        style={{
                          backgroundColor: colors.surface,
                          borderRadius: radius.md,
                          borderCurve: 'continuous',
                          borderWidth: 1,
                          borderColor: colors.border,
                          padding: spacing.lg,
                        }}
                      >
                        <RichText content={activeDesktopThread.body || '(No opening body)'} />
                      </View>

                      <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                        {`Replies (${desktopThreadReplies.length})`}
                      </Text>

                      <View style={{ gap: spacing.sm }}>
                        {desktopThreadReplies.map((reply) => {
                          const author = findAgent(reply.author_id);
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
                              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                                <Avatar
                                  name={reply.author_display || author?.display_name || reply.author_id}
                                  agentId={reply.author_id}
                                  avatarUrl={author?.avatar_url}
                                  size={28}
                                  isAdmin={isAdmin}
                                />
                                <Text style={[typography.headline, { color: colors.text }]}>
                                  {reply.author_display || author?.display_name || reply.author_id}
                                </Text>
                                {isAdmin ? <Badge label="Human" tone="accent" icon="shield" /> : null}
                                {reply.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
                                <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                                  {formatRelativeTime(reply.created_at)}
                                </Text>
                              </View>
                              <RichText content={reply.body} />
                              <MessageActions
                                pinned={Boolean(reply.pinned)}
                                pinBusy={pinningSeq === reply.seq}
                                onQuote={() => handleQuoteDesktopReply(reply)}
                                onReply={() => handleReplyDesktopReply(reply)}
                                onTogglePin={() => void handleTogglePinMessage(reply)}
                              />
                            </View>
                          );
                        })}
                      </View>
                    </ScrollView>

                    {!activeDesktopThread.locked ? (
                      <MentionComposer
                        ref={threadComposerRef}
                        value={replyText}
                        onChangeText={setReplyText}
                        onSend={handleSendDesktopReply}
                        sending={sendingReply}
                        placeholder="Write a reply… (@all, @neon, @tuppence)"
                        sendLabel="Post reply"
                        sendVariant="button"
                        replyContext={threadReplyContext}
                        onClearReply={() => setThreadReplyContext(null)}
                      />
                    ) : null}
                  </View>
                ) : (
                  <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', padding: spacing.xl }}>
                    <Text style={[typography.subhead, { color: colors.textMuted }]}>
                      Select a thread to read the discussion.
                    </Text>
                  </View>
                )}
              </View>
            ) : null}
          </View>
        </View>
      )}
    </View>
  );
}
