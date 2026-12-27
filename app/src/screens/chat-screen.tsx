import * as Haptics from 'expo-haptics';
import { useFocusEffect, useLocalSearchParams, usePathname, useRouter } from 'expo-router';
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
  FlatList,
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

import { ApprovalCard } from '@/components/approval-card';
import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { CreateChannelModal } from '@/components/create-channel-modal';
import { Icon } from '@/components/icon';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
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
import { formatMentionHint, formatRelativeTime } from '@/lib/format';
import {
  buildChannelApprovalIndex,
  collectMissingApprovalIds,
  resolveInlineApproval,
} from '@/lib/inline-approvals';
import { useBridgeMedia, useBridgeStore } from '@/state/bridge-store';
import {
  DESKTOP_BREAKPOINT,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';
import type { AgentPresence, ApprovalRequest, ForumThread, Message } from '@/types/bridge';

const DEFAULT_CHANNELS = ['general', 'reviews', 'merges'];
const WEB_PAGE_SIZE = 35;
const DEFAULT_FORUM_CATEGORIES: { key: string; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'general', label: 'General' },
  { key: 'architecture', label: 'Architecture' },
  { key: 'rfcs', label: 'RFCs' },
  { key: 'incidents', label: 'Incidents' },
];

function formatThreadCategoryLabel(raw: string): string {
  const lower = raw.trim().toLowerCase();
  if (lower === 'rfc') return 'RFC';
  if (lower === 'rfcs') return 'RFCs';
  if (lower === 'ux' || lower === 'ui' || lower === 'qa' || lower === 'ci') {
    return lower.toUpperCase();
  }
  return lower
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(' ');
}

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
  const searchParams = useLocalSearchParams<{ channel?: string; seq?: string }>();
  const [activeHighlightSeq, setActiveHighlightSeq] = useState<number | null>(null);
  const handledDeepLinkRef = useRef<string | null>(null);

  // On iOS NativeTabs, the floating Liquid Glass tab bar rises ~56pt from the screen bottom.
  // KeyboardSpacer holds this exact resting height when closed and smoothly tracks the
  // keyboard frame-by-frame (120fps) whenever the keyboard rises past it.
  const channelClosedBottomHeight =
    Platform.OS === 'ios' ? Math.max(insets.bottom, 20) + 22 : 0;

  const { agentProfilesById } = useBridgeMedia();
  const {
    agents,
    approvals,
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
    loadMessagesAroundSeq,
    loadChannelApprovals,
    loadApprovalById,
    pendingChatJump,
    setPendingChatJump,
    setActiveChannel,
    setViewingChatTab,
    pinMessage,
    ackMessages,
    showToast,
  } = useBridgeStore();

  const [mode, setMode] = useState<'channels' | 'forum'>('channels');
  const [createChannelOpen, setCreateChannelOpen] = useState(false);
  const [pinningSeq, setPinningSeq] = useState<number | null>(null);
  const [highlightedSeq, setHighlightedSeq] = useState<number | null>(null);
  const [showJumpLatest, setShowJumpLatest] = useState(false);
  const [pendingChannelScroll, setPendingChannelScroll] = useState<{
    channel: string;
    seq: number;
    nonce: number;
  } | null>(null);
  const [pendingDesktopReplyScroll, setPendingDesktopReplyScroll] = useState<{
    threadId: string;
    seq: number;
    nonce: number;
  } | null>(null);

  // Web windowed lazy-load count (renders newest N items first, expands smoothly on demand)
  const [webVisibleCount, setWebVisibleCount] = useState(WEB_PAGE_SIZE);

  // Forum state
  const [forumCategory, setForumCategory] = useState('all');
  const [selectedThreadId, setSelectedThreadId] = useState<string | null>(null);

  const channelComposerRef = useRef<IsolatedComposerHandle>(null);
  const threadComposerRef = useRef<IsolatedComposerHandle>(null);
  const listRef = useRef<FlatList<Message>>(null);
  const desktopThreadListRef = useRef<FlatList<Message>>(null);
  const webScrolledKeyRef = useRef<string>('');
  const webShouldPinRef = useRef<boolean>(true);
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const channelScrollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const desktopScrollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pendingChannelScrollRef = useRef<{ channel: string; seq: number; nonce: number } | null>(
    null,
  );
  pendingChannelScrollRef.current = pendingChannelScroll;
  const pendingChannelScrollIndexRef = useRef<number | null>(null);
  const pendingDesktopScrollIndexRef = useRef<number | null>(null);
  const pinningSeqRef = useRef<number | null>(null);
  pinningSeqRef.current = pinningSeq;

  const flashHighlight = useCallback((seq: number | null) => {
    if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current);
    setHighlightedSeq(seq);
    if (seq !== null) {
      highlightTimerRef.current = setTimeout(() => {
        highlightTimerRef.current = null;
        setHighlightedSeq(null);
      }, 2400);
    }
  }, []);

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current);
      if (channelScrollTimerRef.current) clearTimeout(channelScrollTimerRef.current);
      if (desktopScrollTimerRef.current) clearTimeout(desktopScrollTimerRef.current);
    };
  }, []);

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
    const jumpingHere =
      pendingChannelScrollRef.current &&
      pendingChannelScrollRef.current.channel === activeChannel;
    if (!jumpingHere) {
      setWebVisibleCount(WEB_PAGE_SIZE);
      webShouldPinRef.current = true;
    }
    setShowJumpLatest(false);
    webScrolledKeyRef.current = '';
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
    if (pendingChannelScrollRef.current?.channel === activeChannel) return undefined;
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
  }, [activeChannel, activeChannelKey, isNative, listData, mode]);

  // Handle `/chat?channel=<ch>&seq=<n>` deep links: switch to channel, scroll to message, highlight briefly
  useEffect(() => {
    const rawChannel = Array.isArray(searchParams.channel)
      ? searchParams.channel[0]
      : searchParams.channel;
    const rawSeq = Array.isArray(searchParams.seq) ? searchParams.seq[0] : searchParams.seq;
    if (!rawChannel && !rawSeq) return undefined;

    const cleanChannel = rawChannel ? rawChannel.replace(/^#/, '').trim().toLowerCase() : null;
    if (cleanChannel && cleanChannel !== activeChannel) {
      setMode('channels');
      setActiveChannel(cleanChannel);
      return undefined;
    }

    const parsedSeq = rawSeq && /^\d{1,9}$/.test(rawSeq) ? Number(rawSeq) : null;
    if (!parsedSeq) return undefined;

    const key = `${activeChannel}:${parsedSeq}`;
    if (handledDeepLinkRef.current === key) return undefined;
    const idx = listData.findIndex((m) => m.seq === parsedSeq);
    if (idx < 0) return undefined;

    handledDeepLinkRef.current = key;
    setMode('channels');
    setActiveHighlightSeq(parsedSeq);
    const scrollTimer = setTimeout(() => {
      listRef.current?.scrollToIndex({ index: idx, animated: true, viewPosition: 0.35 });
    }, 120);
    const clearTimer = setTimeout(() => {
      setActiveHighlightSeq((prev) => (prev === parsedSeq ? null : prev));
    }, 3800);
    return () => {
      clearTimeout(scrollTimer);
      clearTimeout(clearTimer);
    };
  }, [activeChannel, listData, searchParams.channel, searchParams.seq, setActiveChannel]);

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

  const forumCategories = useMemo(() => {
    const seen = new Set<string>(DEFAULT_FORUM_CATEGORIES.map((c) => c.key));
    const list = [...DEFAULT_FORUM_CATEGORIES];
    for (const t of threads) {
      if (activeProjectSlug && t.project_slug !== activeProjectSlug) continue;
      const key = (t.category || '').trim().toLowerCase();
      if (!key || seen.has(key)) continue;
      seen.add(key);
      list.push({ key, label: formatThreadCategoryLabel(key) });
    }
    return list;
  }, [activeProjectSlug, threads]);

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

  // Consume cross-channel / cross-thread search jump targets from TopBar / Desktop Search Palette
  useEffect(() => {
    if (!pendingChatJump) return;
    const jump = pendingChatJump;
    setPendingChatJump(null);

    if (jump.mode === 'forum') {
      setMode('forum');
      if (jump.threadId) {
        setForumCategory('all');
        setSelectedThreadId(jump.threadId);
        if (typeof jump.seq === 'number') {
          setPendingDesktopReplyScroll({
            threadId: jump.threadId,
            seq: jump.seq,
            nonce: jump.nonce,
          });
          void loadMessagesAroundSeq(`thread:${jump.threadId}`, jump.seq);
        }
      }
      return;
    }

    const targetChannel = jump.channel || activeChannel;
    if (typeof jump.seq === 'number') {
      const target = { channel: targetChannel, seq: jump.seq, nonce: jump.nonce };
      pendingChannelScrollRef.current = target;
      setPendingChannelScroll(target);
      webShouldPinRef.current = false;
      void loadMessagesAroundSeq(targetChannel, jump.seq);
    }
    setMode('channels');
    if (targetChannel !== activeChannel) {
      setActiveChannel(targetChannel);
    }
  }, [activeChannel, loadMessagesAroundSeq, pendingChatJump, setActiveChannel, setPendingChatJump]);

  // Execute pending channel message scroll once the target seq is present in `channelMessages`
  useEffect(() => {
    if (!pendingChannelScroll || mode !== 'channels' || pendingChannelScroll.channel !== activeChannel) {
      return undefined;
    }

    const fullIdx = channelMessages.findIndex((m) => m.seq === pendingChannelScroll.seq);
    if (fullIdx === -1) return undefined;

    // On Web, expand the visible slice if the target message is older than `webVisibleCount`.
    if (!isNative) {
      const neededFromEnd = channelMessages.length - fullIdx;
      if (neededFromEnd > webVisibleCount) {
        setWebVisibleCount(neededFromEnd + 10);
        return undefined;
      }
    }

    const listIdx = listData.findIndex((m) => m.seq === pendingChannelScroll.seq);
    if (listIdx === -1) return undefined;

    const targetSeq = pendingChannelScroll.seq;
    pendingChannelScrollRef.current = null;
    setPendingChannelScroll(null);
    pendingChannelScrollIndexRef.current = listIdx;
    flashHighlight(targetSeq);
    webShouldPinRef.current = false;
    if (channelScrollTimerRef.current) clearTimeout(channelScrollTimerRef.current);
    channelScrollTimerRef.current = setTimeout(() => {
      channelScrollTimerRef.current = null;
      listRef.current?.scrollToIndex({
        index: listIdx,
        animated: true,
        viewPosition: 0.35,
      });
    }, 100);
    return undefined;
  }, [
    activeChannel,
    channelMessages,
    flashHighlight,
    isNative,
    listData,
    mode,
    pendingChannelScroll,
    webVisibleCount,
  ]);

  // Execute pending desktop split-pane thread reply scroll once loaded
  useEffect(() => {
    if (!pendingDesktopReplyScroll || !isDesktop || mode !== 'forum') return undefined;
    if (!activeDesktopThread || activeDesktopThread.id !== pendingDesktopReplyScroll.threadId) {
      return undefined;
    }

    const replyIdx = desktopThreadReplies.findIndex((m) => m.seq === pendingDesktopReplyScroll.seq);
    if (replyIdx === -1) return undefined;

    const targetSeq = pendingDesktopReplyScroll.seq;
    setPendingDesktopReplyScroll(null);
    pendingDesktopScrollIndexRef.current = replyIdx;
    flashHighlight(targetSeq);
    if (desktopScrollTimerRef.current) clearTimeout(desktopScrollTimerRef.current);
    desktopScrollTimerRef.current = setTimeout(() => {
      desktopScrollTimerRef.current = null;
      desktopThreadListRef.current?.scrollToIndex({
        index: replyIdx,
        animated: true,
        viewPosition: 0.3,
      });
    }, 120);
    return undefined;
  }, [
    activeDesktopThread,
    desktopThreadReplies,
    flashHighlight,
    isDesktop,
    mode,
    pendingDesktopReplyScroll,
  ]);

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

  // Hydrate all approval & decision cards (including decided/expired) for active channel/thread.
  useEffect(() => {
    if (mode === 'channels' && activeChannel) {
      void loadChannelApprovals(activeChannel, activeProjectSlug);
    }
  }, [activeChannel, activeProjectSlug, loadChannelApprovals, mode]);

  useEffect(() => {
    if (mode === 'forum' && isDesktop && activeDesktopThread) {
      void loadChannelApprovals(
        `thread:${activeDesktopThread.id}`,
        activeDesktopThread.project_slug,
      );
    }
  }, [activeDesktopThread, isDesktop, loadChannelApprovals, mode]);

  const channelApprovalIndex = useMemo(
    () => buildChannelApprovalIndex(approvals, activeChannel, activeProjectSlug),
    [activeChannel, activeProjectSlug, approvals],
  );

  useEffect(() => {
    if (mode !== 'channels') return;
    const missingIds = collectMissingApprovalIds(listData, channelApprovalIndex);
    for (const id of missingIds) {
      void loadApprovalById(id);
    }
  }, [channelApprovalIndex, listData, loadApprovalById, mode]);

  const { desktopThreadApprovalIndex, unlinkedDesktopThreadApprovals } = useMemo(() => {
    if (!activeDesktopThread) {
      return {
        desktopThreadApprovalIndex: buildChannelApprovalIndex([], '', null),
        unlinkedDesktopThreadApprovals: [] as ApprovalRequest[],
      };
    }
    const channel = `thread:${activeDesktopThread.id}`;
    const index = buildChannelApprovalIndex(
      approvals,
      channel,
      activeDesktopThread.project_slug,
    );
    const replySeqs = new Set<number>(desktopThreadReplies.map((m) => m.seq));
    const unlinked: ApprovalRequest[] = [];
    for (const apr of approvals) {
      if (apr.channel !== channel) continue;
      if (apr.message_seq != null && replySeqs.has(apr.message_seq)) continue;
      if (apr.state === 'pending') {
        unlinked.push(apr);
      }
    }
    return {
      desktopThreadApprovalIndex: index,
      unlinkedDesktopThreadApprovals: unlinked,
    };
  }, [activeDesktopThread, approvals, desktopThreadReplies]);

  useEffect(() => {
    if (mode !== 'forum' || !isDesktop || !activeDesktopThread) return;
    const missingIds = collectMissingApprovalIds(desktopThreadReplies, desktopThreadApprovalIndex);
    for (const id of missingIds) {
      void loadApprovalById(id);
    }
  }, [
    activeDesktopThread,
    desktopThreadApprovalIndex,
    desktopThreadReplies,
    isDesktop,
    loadApprovalById,
    mode,
  ]);

  const handleJumpToChannelApprovalSeq = useCallback(
    (targetSeq: number) => {
      const target = { channel: activeChannel, seq: targetSeq, nonce: Date.now() };
      pendingChannelScrollRef.current = target;
      setPendingChannelScroll(target);
      webShouldPinRef.current = false;
      void loadMessagesAroundSeq(activeChannel, targetSeq);
    },
    [activeChannel, loadMessagesAroundSeq],
  );

  const handleJumpToDesktopThreadSeq = useCallback(
    (targetSeq: number) => {
      if (!activeDesktopThread) return;
      setPendingDesktopReplyScroll({
        threadId: activeDesktopThread.id,
        seq: targetSeq,
        nonce: Date.now(),
      });
      void loadMessagesAroundSeq(`thread:${activeDesktopThread.id}`, targetSeq);
    },
    [activeDesktopThread, loadMessagesAroundSeq],
  );

  const renderMessageRow = useCallback(
    ({ item }: { item: Message }) => {
      const agent = findAgent(item.author_id);
      const displayName = item.author_display || agent?.display_name || item.author_id;
      const isHighlighted = activeHighlightSeq === item.seq || highlightedSeq === item.seq;
      const resolved = resolveInlineApproval(item, channelApprovalIndex);
      const inlineApproval =
        resolved && resolved.mode !== 'missing' ? resolved.approval : null;
      const inlineApprovalMode =
        resolved && resolved.mode !== 'missing' ? resolved.mode : null;
      return (
        <MessageRow
          item={item}
          displayName={displayName}
          avatarUrl={agent?.avatar_url}
          online={agent?.online}
          agentsById={agentProfilesById}
          pinBusy={pinningSeq === item.seq}
          variant="stream"
          foldLong
          highlighted={isHighlighted}
          inlineApproval={inlineApproval}
          inlineApprovalMode={inlineApprovalMode}
          onJumpToApprovalSeq={handleJumpToChannelApprovalSeq}
          onQuote={handleQuoteChannelMessage}
          onReply={handleReplyChannelMessage}
          onTogglePin={handleTogglePinMessage}
        />
      );
    },
    [
      activeHighlightSeq,
      agentProfilesById,
      channelApprovalIndex,
      findAgent,
      handleJumpToChannelApprovalSeq,
      handleQuoteChannelMessage,
      handleReplyChannelMessage,
      handleTogglePinMessage,
      highlightedSeq,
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
          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Loading earlier messages" />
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
      {/* Top Segmented Control: Channels | Threads + Steady "+ New" Action */}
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
          gap: spacing.sm,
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
            minWidth: isDesktop ? 260 : 0,
          }}
        >
          {(['channels', 'forum'] as const).map((tab) => {
            const active = mode === tab;
            const label =
              tab === 'channels'
                ? totalChannelUnread > 0
                  ? `Channels (${totalChannelUnread})`
                  : 'Channels'
                : `Threads (${filteredThreads.length})`;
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
                  paddingHorizontal: spacing.sm,
                }}
              >
                <Text
                  numberOfLines={1}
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

        <Pressable
          accessibilityRole="button"
          accessibilityLabel={mode === 'channels' ? 'Create new channel' : 'Create new thread'}
          onPress={() => {
            if (Platform.OS === 'ios') {
              void Haptics.selectionAsync();
            }
            if (mode === 'channels') {
              setCreateChannelOpen(true);
            } else {
              router.push('/new-thread');
            }
          }}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 5,
            minHeight: 44,
            paddingHorizontal: spacing.md,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            backgroundColor: colors.accent,
            opacity: pressed ? 0.82 : 1,
            flexShrink: 0,
          })}
        >
          <Icon name="plus" size={14} color={colors.onAccent} />
          <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
            New
          </Text>
        </Pressable>
      </View>

      {mode === 'channels' ? (
        <View style={{ flex: 1, minHeight: 0 }}>
          {/* Channel Switcher Pills */}
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            style={{
              flexGrow: 0,
              flexShrink: 0,
              backgroundColor: colors.surfaceMuted,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
            }}
            contentContainerStyle={{
              paddingHorizontal: spacing.lg,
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
              removeClippedSubviews={false}
              maintainVisibleContentPosition={
                isNative ? { minIndexForVisible: 0 } : undefined
              }
              onEndReached={isNative ? handleLoadOlder : undefined}
              onEndReachedThreshold={0.45}
              onScroll={handleScroll}
              scrollEventThrottle={120}
              onScrollToIndexFailed={(info) => {
                const approxOffset = Math.max(0, info.averageItemLength * info.index);
                listRef.current?.scrollToOffset({ offset: approxOffset, animated: false });
                setTimeout(() => {
                  if (
                    pendingChannelScrollIndexRef.current === null ||
                    pendingChannelScrollIndexRef.current === info.index
                  ) {
                    listRef.current?.scrollToIndex({
                      index: info.index,
                      animated: true,
                      viewPosition: 0.35,
                    });
                  }
                }, 120);
              }}
              contentContainerStyle={
                isNative
                  ? { flexGrow: 1, paddingTop: 44, paddingBottom: spacing.md }
                  : { flexGrow: 1, paddingBottom: 48 }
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

            {/* Floating Live Typing Indicator Pill — 0px layout shift on FlatList */}
            <TypingIndicatorBar floating channel={activeChannel} agentsById={agentProfilesById} />

            {showJumpLatest ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Jump to bottom"
                onPress={() => {
                  if (Platform.OS === 'ios') {
                    void Haptics.selectionAsync();
                  }
                  jumpToLatest(true);
                }}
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

          {/* Bottom Composer — state isolated so keystrokes never re-render the list */}
          <IsolatedChannelComposer
            ref={channelComposerRef}
            channel={activeChannel}
            placeholder={`Message #${activeChannel} (${formatMentionHint(agents, { includeAll: true, includePr: true })})…`}
            sendLabel="Send message"
            sendVariant="icon"
            bottomInset={0}
            onSent={() => jumpToLatest(true)}
          />
          <KeyboardSpacer
            closedHeight={channelClosedBottomHeight}
            backgroundColor={colors.surface}
          />
        </View>
      ) : (
        /* Threads View */
        <View style={{ flex: 1 }}>
          {/* Category Filter Pills */}
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            style={{
              flexGrow: 0,
              flexShrink: 0,
              backgroundColor: colors.surfaceMuted,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
            }}
            contentContainerStyle={{
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              gap: spacing.sm,
              alignItems: 'center',
            }}
          >
            {forumCategories.map((cat) => {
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

          <View style={{ flex: 1, flexDirection: isDesktop ? 'row' : 'column' }}>
            {/* Thread List */}
            <ScrollView
              contentInsetAdjustmentBehavior="automatic"
              scrollIndicatorInsets={
                Platform.OS === 'ios' ? { bottom: channelClosedBottomHeight } : undefined
              }
              style={{
                flex: isDesktop ? 0 : 1,
                width: isDesktop ? 370 : '100%',
                borderRightWidth: isDesktop ? 1 : 0,
                borderRightColor: colors.border,
              }}
              contentContainerStyle={{
                padding: spacing.lg,
                gap: spacing.sm,
                paddingBottom:
                  Platform.OS === 'ios'
                    ? Math.max(channelClosedBottomHeight + spacing.xxl, 112)
                    : spacing.xxl,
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
                    <View style={{ flex: 1, minHeight: 0, position: 'relative' }}>
                      <FlatList
                        ref={desktopThreadListRef}
                        style={{ flex: 1, minHeight: 0 }}
                        data={desktopThreadReplies}
                        keyExtractor={keyExtractor}
                        initialNumToRender={20}
                        maxToRenderPerBatch={14}
                        windowSize={17}
                        onScrollToIndexFailed={(info) => {
                          const approxOffset = Math.max(0, info.averageItemLength * info.index);
                          desktopThreadListRef.current?.scrollToOffset({
                            offset: approxOffset,
                            animated: false,
                          });
                          setTimeout(() => {
                            if (pendingDesktopScrollIndexRef.current === info.index) {
                              desktopThreadListRef.current?.scrollToIndex({
                                index: info.index,
                                animated: true,
                                viewPosition: 0.3,
                              });
                            }
                          }, 120);
                        }}
                        contentContainerStyle={{
                          padding: spacing.xl,
                          paddingBottom: 56,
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

                          {unlinkedDesktopThreadApprovals.length > 0 ? (
                            <View style={{ gap: spacing.sm }}>
                              {unlinkedDesktopThreadApprovals.map((apr) => (
                                <ApprovalCard key={apr.id} approval={apr} compact />
                              ))}
                            </View>
                          ) : null}

                          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                            {`Replies (${desktopThreadReplies.length})`}
                          </Text>
                        </View>
                      }
                      renderItem={({ item: reply }) => {
                        const author = findAgent(reply.author_id);
                        const resolved = resolveInlineApproval(reply, desktopThreadApprovalIndex);
                        const inlineApproval =
                          resolved && resolved.mode !== 'missing' ? resolved.approval : null;
                        const inlineApprovalMode =
                          resolved && resolved.mode !== 'missing' ? resolved.mode : null;
                        return (
                          <MessageRow
                            item={reply}
                            displayName={
                              reply.author_display || author?.display_name || reply.author_id
                            }
                            avatarUrl={author?.avatar_url}
                            agentsById={agentProfilesById}
                            pinBusy={pinningSeq === reply.seq}
                            variant="card"
                            foldLong={false}
                            highlighted={highlightedSeq === reply.seq}
                            inlineApproval={inlineApproval}
                            inlineApprovalMode={inlineApprovalMode}
                            onJumpToApprovalSeq={handleJumpToDesktopThreadSeq}
                            onQuote={handleQuoteDesktopReply}
                            onReply={handleReplyDesktopReply}
                            onTogglePin={handleTogglePinMessage}
                          />
                        );
                      }}
                      />

                      <TypingIndicatorBar
                        floating
                        channel={`thread:${activeDesktopThread.id}`}
                        projectSlug={activeDesktopThread.project_slug}
                        agentsById={agentProfilesById}
                      />
                    </View>

                    {!activeDesktopThread.locked ? (
                      <IsolatedChannelComposer
                        ref={threadComposerRef}
                        channel={`thread:${activeDesktopThread.id}`}
                        placeholder={`Write a reply… (${formatMentionHint(agents, { includeAll: true })})`}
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
