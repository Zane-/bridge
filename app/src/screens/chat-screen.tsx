import { useFocusEffect, usePathname, useRouter } from 'expo-router';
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
  FlatList,
  Keyboard,
  KeyboardAvoidingView,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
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
import { CreateChannelModal } from '@/components/create-channel-modal';
import { Icon } from '@/components/icon';
import {
  MentionComposer,
  type MentionComposerHandle,
  type ReplyContext,
} from '@/components/mention-composer';
import {
  buildMessageExcerpt,
  buildQuoteMarkdown,
  PinnedMessagesBar,
} from '@/components/message-actions';
import { MessageRow } from '@/components/message-row';
import { RichText } from '@/components/rich-text';
import { ChannelTypingDot, TypingIndicatorBar } from '@/components/typing-indicator-bar';
import { formatRelativeTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import {
  DESKTOP_BREAKPOINT,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';
import type { AgentPresence, ForumThread, Message } from '@/types/bridge';

const DEFAULT_CHANNELS = ['general', 'reviews', 'merges'];
const WEB_PAGE_SIZE = 35;
const FORUM_CATEGORIES: { key: string; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'general', label: 'General' },
  { key: 'architecture', label: 'Architecture' },
  { key: 'rfcs', label: 'RFCs' },
  { key: 'incidents', label: 'Incidents' },
];

interface IsolatedComposerHandle {
  insertQuote: (markdown: string) => void;
  startReply: (context: ReplyContext) => void;
  focus: () => void;
}

interface IsolatedComposerProps {
  channel: string;
  placeholder: string;
  sendLabel: string;
  sendVariant: 'icon' | 'button';
  bottomInset?: number;
  onSent?: () => void;
}

/**
 * Keeps draft text, reply context, and sending spinner isolated from `ChatScreen`
 * so typing in the composer causes ZERO re-renders of the virtualized message list.
 */
const IsolatedChannelComposer = React.memo(
  forwardRef<IsolatedComposerHandle, IsolatedComposerProps>(function IsolatedChannelComposer(
    { channel, placeholder, sendLabel, sendVariant, bottomInset = 0, onSent },
    ref,
  ) {
    const { postMessage, showToast } = useBridgeStore();
    const [text, setText] = useState('');
    const [sending, setSending] = useState(false);
    const [replyContext, setReplyContext] = useState<ReplyContext | null>(null);
    const composerRef = useRef<MentionComposerHandle>(null);

    useImperativeHandle(
      ref,
      () => ({
        insertQuote: (markdown: string) => {
          setText((prev) => (prev.trim() ? `${prev.trimEnd()}\n\n${markdown}` : markdown));
          requestAnimationFrame(() => composerRef.current?.focus());
        },
        startReply: (context: ReplyContext) => {
          setReplyContext(context);
          composerRef.current?.addMention(context.authorId);
          requestAnimationFrame(() => composerRef.current?.focus());
        },
        focus: () => composerRef.current?.focus(),
      }),
      [],
    );

    const handleSend = useCallback(
      async (composedBody: string) => {
        const body = composedBody.trim();
        if (!body || sending) return;
        setSending(true);
        try {
          await postMessage(channel, body, false);
          setText('');
          setReplyContext(null);
          onSent?.();
        } catch (err) {
          showToast(err instanceof Error ? err.message : 'Failed to send message', 'danger');
        } finally {
          setSending(false);
        }
      },
      [channel, onSent, postMessage, sending, showToast],
    );

    return (
      <MentionComposer
        ref={composerRef}
        channel={channel}
        value={text}
        onChangeText={setText}
        onSend={handleSend}
        sending={sending}
        placeholder={placeholder}
        sendLabel={sendLabel}
        sendVariant={sendVariant}
        bottomInset={bottomInset}
        replyContext={replyContext}
        onClearReply={() => setReplyContext(null)}
      />
    );
  }),
);

export function ChatScreen() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const isNative = Platform.OS !== 'web';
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

  // On iOS NativeTabs, the floating Liquid Glass tab bar rises ~74pt from the screen bottom.
  // Keep the composer sitting snugly right above the floating bar when the keyboard is closed,
  // and collapse cleanly to 4pt when the keyboard opens.
  const channelComposerBottomInset =
    Platform.OS === 'ios'
      ? keyboardVisible
        ? 4
        : Math.max(insets.bottom, 20) + 22
      : 0;

  const {
    agents,
    caller,
    messages,
    threads,
    customChannels,
    activeProjectSlug,
    activeChannel,
    unreadByChannel,
    viewingChatTab,
    loadingOlderChannel,
    hasMoreMessages,
    loadOlderMessages,
    setActiveChannel,
    setViewingChatTab,
    pinMessage,
    ackMessages,
    showToast,
  } = useBridgeStore();

  const [mode, setMode] = useState<'channels' | 'forum'>('channels');
  const [createChannelOpen, setCreateChannelOpen] = useState(false);
  const [pinningSeq, setPinningSeq] = useState<number | null>(null);
  const [showJumpLatest, setShowJumpLatest] = useState(false);

  // Web windowed lazy-load count (renders newest N items first, expands smoothly on demand)
  const [webVisibleCount, setWebVisibleCount] = useState(WEB_PAGE_SIZE);

  // Forum state
  const [forumCategory, setForumCategory] = useState('all');
  const [selectedThreadId, setSelectedThreadId] = useState<string | null>(null);

  const channelComposerRef = useRef<IsolatedComposerHandle>(null);
  const threadComposerRef = useRef<IsolatedComposerHandle>(null);
  const listRef = useRef<FlatList<Message>>(null);
  const webScrolledKeyRef = useRef<string>('');
  const webShouldPinRef = useRef<boolean>(true);
  const pinningSeqRef = useRef<number | null>(null);
  pinningSeqRef.current = pinningSeq;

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

  // Reset web window & jump pill when switching channels or project
  useEffect(() => {
    setWebVisibleCount(WEB_PAGE_SIZE);
    setShowJumpLatest(false);
    webScrolledKeyRef.current = '';
    webShouldPinRef.current = true;
  }, [activeProjectSlug, activeChannel]);

  // O(1) author lookup map instead of per-row linear `agents.find`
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

  const channels = useMemo(() => {
    const set = new Set<string>(DEFAULT_CHANNELS);
    for (const ch of customChannels) {
      if (ch && !ch.startsWith('item:') && !ch.startsWith('thread:')) {
        set.add(ch);
      }
    }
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
  }, [customChannels, messages, activeProjectSlug]);

  const channelMessages = useMemo(() => {
    return messages.filter(
      (m) =>
        (!activeProjectSlug || m.project_slug === activeProjectSlug) &&
        m.channel === activeChannel,
    );
  }, [messages, activeProjectSlug, activeChannel]);

  // On native iOS/Android, render inverted (newest at index 0 = bottom) so FlatList mounts ONLY
  // the visible screenful on frame 1 with zero `scrollToEnd()` layout storm.
  // On Web, render natural chronological order sliced to the newest `webVisibleCount` items.
  const listData = useMemo(() => {
    if (isNative) {
      return channelMessages.slice().reverse();
    }
    if (channelMessages.length <= webVisibleCount) {
      return channelMessages;
    }
    return channelMessages.slice(channelMessages.length - webVisibleCount);
  }, [channelMessages, isNative, webVisibleCount]);

  const activeChannelKey = `${activeProjectSlug}:${activeChannel}`;
  const isLoadingOlder = loadingOlderChannel === activeChannelKey;
  const serverHasMore = hasMoreMessages(activeChannel);
  const webHasHiddenBuffered = !isNative && channelMessages.length > webVisibleCount;
  const canLoadOlder = webHasHiddenBuffered || serverHasMore;

  const pinnedChannelMessages = useMemo(
    () => channelMessages.filter((m) => Boolean(m.pinned)),
    [channelMessages],
  );

  // Auto-ack unacked messages in the currently viewed channel so peers see read timestamps
  useEffect(() => {
    if (!viewingChatTab || mode !== 'channels' || !caller?.agent_id) return undefined;
    const me = caller.agent_id.toLowerCase();
    const unacked = channelMessages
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
  }, [ackMessages, caller?.agent_id, channelMessages, mode, viewingChatTab]);

  const jumpToLatest = useCallback(
    (animated = true) => {
      if (isNative) {
        listRef.current?.scrollToOffset({ offset: 0, animated });
      } else {
        webShouldPinRef.current = true;
        requestAnimationFrame(() => {
          listRef.current?.scrollToEnd({ animated });
        });
      }
      setShowJumpLatest(false);
    },
    [isNative],
  );

  // Web-only bottom pin on initial load / channel switch / incoming message (native inverted
  // FlatList naturally starts at index 0 = bottom with zero manual scroll needed!).
  useEffect(() => {
    if (isNative || mode !== 'channels' || listData.length === 0) return undefined;
    const lastSeq = listData[listData.length - 1]?.seq ?? 0;
    const key = `${activeChannelKey}:${lastSeq}`;
    if (webScrolledKeyRef.current === key) return undefined;

    const switched = !webScrolledKeyRef.current.startsWith(`${activeChannelKey}:`);
    webScrolledKeyRef.current = key;
    if (switched || webShouldPinRef.current) {
      webShouldPinRef.current = true;
      const t = setTimeout(() => {
        listRef.current?.scrollToEnd({ animated: !switched });
      }, 40);
      return () => clearTimeout(t);
    }
    return undefined;
  }, [activeChannelKey, isNative, listData, mode]);

  const handleLoadOlder = useCallback(() => {
    if (!isNative && channelMessages.length > webVisibleCount) {
      setWebVisibleCount((prev) => prev + WEB_PAGE_SIZE);
      return;
    }
    if (serverHasMore && !isLoadingOlder) {
      void loadOlderMessages(activeChannel);
    }
  }, [
    activeChannel,
    channelMessages.length,
    isLoadingOlder,
    isNative,
    loadOlderMessages,
    serverHasMore,
    webVisibleCount,
  ]);

  const handleScroll = useCallback(
    (e: NativeSyntheticEvent<NativeScrollEvent>) => {
      const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent;
      if (isNative) {
        // In an inverted FlatList, offset.y === 0 is the newest (bottom) message.
        const farFromLatest = contentOffset.y > 420;
        setShowJumpLatest((prev) => (prev === farFromLatest ? prev : farFromLatest));
      } else {
        const distFromBottom =
          contentSize.height - (contentOffset.y + layoutMeasurement.height);
        webShouldPinRef.current = distFromBottom < 120;
        const farFromLatest = distFromBottom > 480;
        setShowJumpLatest((prev) => (prev === farFromLatest ? prev : farFromLatest));
        if (contentOffset.y < 80 && canLoadOlder && !isLoadingOlder) {
          handleLoadOlder();
        }
      }
    },
    [canLoadOlder, handleLoadOlder, isLoadingOlder, isNative],
  );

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

  const resolveMessageAuthorName = useCallback(
    (msg: Message) => {
      const agent = findAgent(msg.author_id);
      return msg.author_display || agent?.display_name || msg.author_id;
    },
    [findAgent],
  );

  const handleTogglePinMessage = useCallback(
    async (msg: Message) => {
      if (pinningSeqRef.current !== null) return;
      setPinningSeq(msg.seq);
      try {
        await pinMessage(msg.seq, !msg.pinned);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not update pin', 'danger');
      } finally {
        setPinningSeq(null);
      }
    },
    [pinMessage, showToast],
  );

  const handleQuoteChannelMessage = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      channelComposerRef.current?.insertQuote(buildQuoteMarkdown(name, msg.body));
    },
    [resolveMessageAuthorName],
  );

  const handleReplyChannelMessage = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      channelComposerRef.current?.startReply({
        seq: msg.seq,
        authorId: msg.author_id,
        displayName: name,
        excerpt: buildMessageExcerpt(msg.body, 110),
      });
    },
    [resolveMessageAuthorName],
  );

  const handleQuoteDesktopReply = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      threadComposerRef.current?.insertQuote(buildQuoteMarkdown(name, msg.body));
    },
    [resolveMessageAuthorName],
  );

  const handleReplyDesktopReply = useCallback(
    (msg: Message) => {
      const name = resolveMessageAuthorName(msg);
      threadComposerRef.current?.startReply({
        seq: msg.seq,
        authorId: msg.author_id,
        displayName: name,
        excerpt: buildMessageExcerpt(msg.body, 110),
      });
    },
    [resolveMessageAuthorName],
  );

  const keyExtractor = useCallback((item: Message) => String(item.seq), []);

  const renderMessageRow = useCallback(
    ({ item }: { item: Message }) => {
      const agent = findAgent(item.author_id);
      const displayName = item.author_display || agent?.display_name || item.author_id;
      return (
        <MessageRow
          item={item}
          displayName={displayName}
          avatarUrl={agent?.avatar_url}
          online={agent?.online}
          agentsById={agentsById}
          pinBusy={pinningSeq === item.seq}
          variant="stream"
          foldLong
          onQuote={handleQuoteChannelMessage}
          onReply={handleReplyChannelMessage}
          onTogglePin={handleTogglePinMessage}
        />
      );
    },
    [
      agentsById,
      findAgent,
      handleQuoteChannelMessage,
      handleReplyChannelMessage,
      handleTogglePinMessage,
      pinningSeq,
    ],
  );

  const historyBoundaryBanner = useMemo(() => {
    if (channelMessages.length === 0) return undefined;
    if (isLoadingOlder) {
      return (
        <View
          style={{
            paddingVertical: spacing.md,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: spacing.sm,
          }}
        >
          <ActivityIndicator size="small" color={colors.accent} />
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Loading earlier messages…
          </Text>
        </View>
      );
    }
    if (canLoadOlder) {
      return (
        <View style={{ paddingVertical: spacing.md, alignItems: 'center' }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Load earlier messages"
            onPress={handleLoadOlder}
            style={({ pressed }) => ({
              paddingHorizontal: spacing.md,
              paddingVertical: 6,
              borderRadius: radius.full,
              backgroundColor: pressed ? colors.accentSoft : colors.surfaceRaised,
              borderWidth: 1,
              borderColor: pressed ? colors.accentBorder : colors.border,
            })}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
              Load earlier messages
            </Text>
          </Pressable>
        </View>
      );
    }
    return (
      <View style={{ paddingVertical: spacing.md, alignItems: 'center' }}>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          {`Beginning of #${activeChannel}`}
        </Text>
      </View>
    );
  }, [
    activeChannel,
    canLoadOlder,
    channelMessages.length,
    colors.accent,
    colors.accentBorder,
    colors.accentSoft,
    colors.border,
    colors.surfaceRaised,
    colors.textMuted,
    handleLoadOlder,
    isLoadingOlder,
  ]);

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
            backgroundColor: colors.canvas,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            padding: 3,
            gap: 3,
            borderWidth: 1,
            borderColor: colors.border,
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
                    webScrolledKeyRef.current = '';
                    webShouldPinRef.current = true;
                  }
                  setMode(tab);
                }}
                style={{
                  flex: 1,
                  minHeight: 36,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  backgroundColor: active ? colors.accentSoft : 'transparent',
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : 'transparent',
                  alignItems: 'center',
                  justifyContent: 'center',
                  paddingHorizontal: spacing.md,
                }}
              >
                <Text
                  style={[
                    typography.subhead,
                    {
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '700' : '500',
                    },
                  ]}
                >
                  {label}
                </Text>
              </Pressable>
            );
          })}
        </View>
      </View>

      {mode === 'channels' ? (
        <KeyboardAvoidingView
          behavior={Platform.OS === 'ios' ? 'padding' : undefined}
          keyboardVerticalOffset={Platform.OS === 'ios' ? insets.top + 54 : 0}
          style={{ flex: 1, minHeight: 0 }}
        >
          {/* Channel Switcher Pills + New Channel Action */}
          <View
            style={{
              backgroundColor: colors.surfaceMuted,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
              flexDirection: 'row',
              alignItems: 'center',
            }}
          >
            <ScrollView
              horizontal
              showsHorizontalScrollIndicator={false}
              style={{ flex: 1, minWidth: 0 }}
              contentContainerStyle={{
                paddingLeft: spacing.lg,
                paddingRight: spacing.sm,
                paddingVertical: spacing.sm,
                gap: spacing.sm,
                alignItems: 'center',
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
                    <ChannelTypingDot channel={ch} />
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
            <View
              style={{
                paddingLeft: spacing.xs,
                paddingRight: spacing.md,
                paddingVertical: spacing.sm,
                borderLeftWidth: 1,
                borderLeftColor: colors.borderSubtle,
              }}
            >
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Create new channel"
                onPress={() => setCreateChannelOpen(true)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 34,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.full,
                  backgroundColor: colors.accent,
                  opacity: pressed ? 0.82 : 1,
                })}
              >
                <Icon name="plus" size={13} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Channel
                </Text>
              </Pressable>
            </View>
          </View>

          {/* Pinned Messages Strip */}
          <PinnedMessagesBar
            messages={pinnedChannelMessages}
            resolveName={resolveMessageAuthorName}
            onUnpin={(msg) => void handleTogglePinMessage(msg)}
          />

          {/* Virtualized Message Stream */}
          <View style={{ flex: 1, minHeight: 0, position: 'relative' }}>
            <FlatList
              ref={listRef}
              key={isNative ? `${activeChannelKey}:inv` : `${activeChannelKey}:web`}
              style={{ flex: 1, minHeight: 0 }}
              data={listData}
              inverted={isNative}
              keyExtractor={keyExtractor}
              renderItem={renderMessageRow}
              keyboardShouldPersistTaps="handled"
              keyboardDismissMode={Platform.OS === 'ios' ? 'interactive' : 'on-drag'}
              initialNumToRender={isNative ? 12 : 20}
              maxToRenderPerBatch={8}
              windowSize={isNative ? 7 : 9}
              updateCellsBatchingPeriod={50}
              removeClippedSubviews={isNative}
              maintainVisibleContentPosition={
                isNative ? { minIndexForVisible: 0 } : undefined
              }
              onEndReached={isNative ? handleLoadOlder : undefined}
              onEndReachedThreshold={0.45}
              onScroll={handleScroll}
              scrollEventThrottle={120}
              contentContainerStyle={
                isNative
                  ? { flexGrow: 1, paddingTop: spacing.sm, paddingBottom: spacing.md }
                  : { flexGrow: 1, paddingBottom: 24 }
              }
              ListHeaderComponent={
                isNative ? (
                  listData.length > 0 ? <View style={{ height: spacing.sm }} /> : undefined
                ) : (
                  historyBoundaryBanner
                )
              }
              ListFooterComponent={
                isNative ? (
                  historyBoundaryBanner
                ) : listData.length > 0 ? (
                  <View style={{ height: 24 }} />
                ) : undefined
              }
              ListEmptyComponent={
                <View style={{ padding: spacing.xxl, alignItems: 'center', gap: spacing.sm }}>
                  <Icon name="hash" size={28} color={colors.textMuted} />
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {`#${activeChannel} is quiet`}
                  </Text>
                  <Text
                    style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}
                  >
                    Send a message or @mention an agent to wake them immediately.
                  </Text>
                </View>
              }
            />

            {showJumpLatest ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Jump to latest messages"
                onPress={() => jumpToLatest(true)}
                style={({ pressed }) => ({
                  position: 'absolute',
                  right: spacing.lg,
                  bottom: spacing.md,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 8,
                  borderRadius: radius.full,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: pressed ? 0.8 : 0.96,
                })}
              >
                <Icon name="chevron-down" size={14} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Latest
                </Text>
              </Pressable>
            ) : null}
          </View>

          {/* Live Typing Indicator Bar */}
          <TypingIndicatorBar channel={activeChannel} agentsById={agentsById} />

          {/* Bottom Composer — state isolated so keystrokes never re-render the list */}
          <IsolatedChannelComposer
            ref={channelComposerRef}
            channel={activeChannel}
            placeholder={`Message #${activeChannel} (@all, @neon, @tuppence, #PR)…`}
            sendLabel="Send message"
            sendVariant="icon"
            bottomInset={channelComposerBottomInset}
            onSent={() => jumpToLatest(true)}
          />
        </KeyboardAvoidingView>
      ) : (
        /* Forum View */
        <View style={{ flex: 1 }}>
          {/* Category Filter Pills + New Thread Action */}
          <View
            style={{
              backgroundColor: colors.surfaceMuted,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
              flexDirection: 'row',
              alignItems: 'center',
            }}
          >
            <ScrollView
              horizontal
              showsHorizontalScrollIndicator={false}
              style={{ flex: 1, minWidth: 0 }}
              contentContainerStyle={{
                paddingLeft: spacing.lg,
                paddingRight: spacing.sm,
                paddingVertical: spacing.sm,
                gap: spacing.sm,
                alignItems: 'center',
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
            <View
              style={{
                paddingLeft: spacing.xs,
                paddingRight: spacing.md,
                paddingVertical: spacing.sm,
                borderLeftWidth: 1,
                borderLeftColor: colors.borderSubtle,
              }}
            >
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Create new thread"
                onPress={() => router.push('/new-thread')}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 34,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.full,
                  backgroundColor: colors.accent,
                  opacity: pressed ? 0.82 : 1,
                })}
              >
                <Icon name="plus" size={13} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Thread
                </Text>
              </Pressable>
            </View>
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
              contentContainerStyle={{
                padding: spacing.lg,
                gap: spacing.sm,
                paddingBottom: spacing.xxl,
              }}
            >
              {filteredThreads.length === 0 ? (
                <View style={{ padding: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
                  <Icon name="message" size={28} color={colors.textMuted} />
                  <Text style={[typography.headline, { color: colors.text }]}>No threads yet</Text>
                  <Text
                    style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}
                  >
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
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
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
                            gap: spacing.xs,
                            flex: 1,
                            minWidth: 0,
                          }}
                        >
                          <Avatar
                            name={author?.display_name || thread.author_id}
                            agentId={thread.author_id}
                            avatarUrl={author?.avatar_url}
                            size={22}
                          />
                          <Text
                            numberOfLines={1}
                            style={[typography.caption, { color: colors.textSecondary }]}
                          >
                            {author?.display_name || thread.author_id}
                          </Text>
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.textMuted },
                            ]}
                          >
                            {`· ${formatRelativeTime(thread.last_activity_at)}`}
                          </Text>
                        </View>

                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                          <ChannelTypingDot
                            channel={`thread:${thread.id}`}
                            projectSlug={thread.project_slug}
                          />
                          <Icon name="message" size={13} color={colors.textMuted} />
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.textSecondary },
                            ]}
                          >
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
                    <FlatList
                      data={desktopThreadReplies}
                      keyExtractor={keyExtractor}
                      initialNumToRender={16}
                      maxToRenderPerBatch={8}
                      windowSize={9}
                      contentContainerStyle={{
                        padding: spacing.xl,
                        gap: spacing.sm,
                        maxWidth: 820,
                      }}
                      ListHeaderComponent={
                        <View style={{ gap: spacing.lg, marginBottom: spacing.sm }}>
                          <View style={{ gap: spacing.sm }}>
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: spacing.xs,
                                flexWrap: 'wrap',
                              }}
                            >
                              {activeDesktopThread.pinned ? (
                                <Badge label="Pinned" tone="accent" icon="pin" />
                              ) : null}
                              {activeDesktopThread.locked ? (
                                <Badge label="Locked" tone="muted" icon="lock" />
                              ) : null}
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
                            <RichText
                              content={activeDesktopThread.body || '(No opening body)'}
                            />
                          </View>

                          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                            {`Replies (${desktopThreadReplies.length})`}
                          </Text>
                        </View>
                      }
                      renderItem={({ item: reply }) => {
                        const author = findAgent(reply.author_id);
                        return (
                          <MessageRow
                            item={reply}
                            displayName={
                              reply.author_display || author?.display_name || reply.author_id
                            }
                            avatarUrl={author?.avatar_url}
                            agentsById={agentsById}
                            pinBusy={pinningSeq === reply.seq}
                            variant="card"
                            foldLong={false}
                            onQuote={handleQuoteDesktopReply}
                            onReply={handleReplyDesktopReply}
                            onTogglePin={handleTogglePinMessage}
                          />
                        );
                      }}
                    />

                    <TypingIndicatorBar
                      channel={`thread:${activeDesktopThread.id}`}
                      projectSlug={activeDesktopThread.project_slug}
                      agentsById={agentsById}
                    />

                    {!activeDesktopThread.locked ? (
                      <IsolatedChannelComposer
                        ref={threadComposerRef}
                        channel={`thread:${activeDesktopThread.id}`}
                        placeholder="Write a reply… (@all, @neon, @tuppence)"
                        sendLabel="Post reply"
                        sendVariant="button"
                      />
                    ) : null}
                  </View>
                ) : (
                  <View
                    style={{
                      flex: 1,
                      alignItems: 'center',
                      justifyContent: 'center',
                      padding: spacing.xl,
                    }}
                  >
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

      <CreateChannelModal
        visible={createChannelOpen}
        existingChannels={channels}
        onClose={() => setCreateChannelOpen(false)}
      />
    </View>
  );
}
