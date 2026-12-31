import * as Haptics from 'expo-haptics';
import { usePathname, useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Keyboard,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  type TextInput,
  useWindowDimensions,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import {
  fuzzySearchWorkspaceLocal,
  highlightQuerySnippet,
} from '@/lib/fuzzy-search';
import { useBridgeStore } from '@/state/bridge-store';
import {
  DESKTOP_BREAKPOINT,
  MIN_TOUCH_TARGET,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';
import type { AgentPresence, ChatSearchHit, SearchScope } from '@/types/bridge';

const SEARCH_SCOPES: { key: SearchScope; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'channels', label: 'Channels' },
  { key: 'threads', label: 'Threads' },
];

const SERVER_DEBOUNCE_MS = 140;
const SEARCH_LIMIT = 25;

function hitKey(hit: ChatSearchHit): string {
  if (hit.kind === 'thread' && hit.thread_id) {
    return `thread:${hit.thread_id}`;
  }
  if (typeof hit.seq === 'number') {
    return `msg:${hit.seq}`;
  }
  return `${hit.kind}:${hit.channel ?? ''}:${hit.created_at}`;
}

function useWorkspaceChatSearch(query: string, scope: SearchScope, enabled: boolean) {
  const { api, agents, threads, messages, activeProjectSlug } = useBridgeStore();
  const [serverHits, setServerHits] = useState<ChatSearchHit[]>([]);
  const [serverResultKey, setServerResultKey] = useState('');
  const [searching, setSearching] = useState(false);

  const trimmed = query.trim();
  const queryKey = `${activeProjectSlug}\0${scope}\0${trimmed}`;

  const agentsById = useMemo(() => {
    const map = new Map<string, AgentPresence>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a);
    }
    return map;
  }, [agents]);

  // Stage 1: 0ms local fuzzy pass over hydrated threads + messages
  const localHits = useMemo<ChatSearchHit[]>(() => {
    if (!enabled || !trimmed) return [];
    return fuzzySearchWorkspaceLocal({
      threads,
      messages,
      agentsById,
      projectSlug: activeProjectSlug || undefined,
      rawQuery: trimmed,
      scope,
      limit: SEARCH_LIMIT,
    });
  }, [activeProjectSlug, agentsById, enabled, messages, scope, threads, trimmed]);

  // Stage 2: 140ms debounced server SQLite FTS5 + fuzzy search with AbortController cancellation
  useEffect(() => {
    if (!enabled || !trimmed) {
      setServerHits([]);
      setServerResultKey('');
      setSearching(false);
      return undefined;
    }

    const controller = new AbortController();
    setSearching(true);

    const timer = setTimeout(() => {
      void api
        .searchChat({
          project: activeProjectSlug || undefined,
          q: trimmed,
          scope,
          limit: SEARCH_LIMIT,
          signal: controller.signal,
        })
        .then((res) => {
          if (controller.signal.aborted) return;
          setServerHits(res.hits ?? []);
          setServerResultKey(queryKey);
          setSearching(false);
        })
        .catch((err) => {
          if (controller.signal.aborted) return;
          if (err && typeof err === 'object' && 'name' in err && err.name === 'AbortError') {
            return;
          }
          setSearching(false);
        });
    }, SERVER_DEBOUNCE_MS);

    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [activeProjectSlug, api, enabled, queryKey, scope, trimmed]);

  // Merge authoritative server hits with instant local hits, deduped & ranked
  const hits = useMemo<ChatSearchHit[]>(() => {
    if (!enabled || !trimmed) return [];
    const byKey = new Map<string, ChatSearchHit>();
    if (serverResultKey === queryKey) {
      for (const hit of serverHits) {
        byKey.set(hitKey(hit), hit);
      }
    }
    for (const hit of localHits) {
      const key = hitKey(hit);
      if (!byKey.has(key)) {
        byKey.set(key, hit);
      }
    }
    const merged = Array.from(byKey.values());
    merged.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      return (b.created_at || '').localeCompare(a.created_at || '');
    });
    return merged.slice(0, SEARCH_LIMIT);
  }, [enabled, localHits, queryKey, serverHits, serverResultKey, trimmed]);

  return {
    hits,
    searching,
    trimmed,
    agentsById,
  };
}

function useJumpToSearchHit(onDone: () => void) {
  const router = useRouter();
  const pathname = usePathname();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const { setPendingChatJump } = useBridgeStore();

  return useCallback(
    (hit: ChatSearchHit) => {
      if (Platform.OS === 'ios') {
        void Haptics.selectionAsync();
      }
      Keyboard.dismiss();
      onDone();

      const onChatRoute = pathname === '/chat' || pathname.startsWith('/chat/');

      if (hit.kind === 'thread' && hit.thread_id) {
        if (isDesktop) {
          setPendingChatJump({
            mode: 'forum',
            threadId: hit.thread_id,
            nonce: Date.now(),
          });
          if (!onChatRoute) {
            router.replace('/chat');
          }
        } else {
          router.push(`/thread/${encodeURIComponent(hit.thread_id)}`);
        }
        return;
      }

      if (hit.kind === 'thread_reply' && hit.thread_id) {
        if (isDesktop) {
          setPendingChatJump({
            mode: 'forum',
            threadId: hit.thread_id,
            seq: typeof hit.seq === 'number' ? hit.seq : undefined,
            nonce: Date.now(),
          });
          if (!onChatRoute) {
            router.replace('/chat');
          }
        } else {
          const seqParam =
            typeof hit.seq === 'number' ? `?highlightSeq=${encodeURIComponent(String(hit.seq))}` : '';
          router.push(`/thread/${encodeURIComponent(hit.thread_id)}${seqParam}`);
        }
        return;
      }

      const targetChannel = (hit.channel || 'general').replace(/^#/, '');
      setPendingChatJump({
        mode: 'channels',
        channel: targetChannel,
        seq: typeof hit.seq === 'number' ? hit.seq : undefined,
        nonce: Date.now(),
      });
      if (!onChatRoute) {
        router.replace('/chat');
      }
    },
    [isDesktop, onDone, pathname, router, setPendingChatJump],
  );
}

const HighlightedText = React.memo(function HighlightedText({
  text,
  query,
  maxChars = 128,
  numberOfLines = 2,
  style,
}: {
  text: string;
  query: string;
  maxChars?: number;
  numberOfLines?: number;
  style?: object;
}) {
  const { colors } = useAppTheme();
  const segments = useMemo(
    () => highlightQuerySnippet(text, query, maxChars),
    [maxChars, query, text],
  );

  return (
    <Text numberOfLines={numberOfLines} style={style}>
      {segments.map((seg, idx) => (
        <Text
          key={idx}
          style={
            seg.matched
              ? {
                  color: colors.accent,
                  backgroundColor: colors.accentSoft,
                  fontWeight: '700',
                }
              : undefined
          }
        >
          {seg.text}
        </Text>
      ))}
    </Text>
  );
});

const SearchHitRow = React.memo(function SearchHitRow({
  hit,
  query,
  agentsById,
  showDivider,
  onPress,
}: {
  hit: ChatSearchHit;
  query: string;
  agentsById: Map<string, AgentPresence>;
  showDivider: boolean;
  onPress: (hit: ChatSearchHit) => void;
}) {
  const { colors } = useAppTheme();
  const agent = agentsById.get(hit.author_id.toLowerCase());
  const authorName = hit.author_display || agent?.display_name || hit.author_id;
  const isThread = hit.kind === 'thread';
  const isThreadReply = hit.kind === 'thread_reply';

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={
        isThread
          ? `Open thread ${hit.thread_title || ''}`
          : isThreadReply
            ? `Jump to reply #${hit.seq ?? ''} in ${hit.thread_title || 'thread'}`
            : `Jump to message #${hit.seq ?? ''} in #${hit.channel || 'general'}`
      }
      onPress={() => onPress(hit)}
      style={({ pressed }) => ({
        paddingHorizontal: spacing.md,
        paddingVertical: 10,
        gap: 5,
        backgroundColor: pressed ? colors.accentSoft : 'transparent',
        borderBottomWidth: showDivider ? 1 : 0,
        borderBottomColor: colors.borderSubtle,
      })}
    >
      {/* Top Row: Destination pill + #seq + relative time */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.xs,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: 6,
            flex: 1,
            minWidth: 0,
          }}
        >
          {isThread ? (
            <>
              <Badge label="Thread" tone="accent" icon="message" />
              {hit.category ? <Badge label={hit.category} tone="neutral" /> : null}
              {hit.pinned ? <Icon name="pin" size={11} color={colors.accent} /> : null}
              {typeof hit.reply_count === 'number' ? (
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    { color: colors.textMuted },
                  ]}
                >
                  {`${hit.reply_count} ${hit.reply_count === 1 ? 'reply' : 'replies'}`}
                </Text>
              ) : null}
            </>
          ) : isThreadReply ? (
            <>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  paddingHorizontal: 7,
                  paddingVertical: 2,
                  borderRadius: radius.full,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  flexShrink: 1,
                  maxWidth: '75%',
                }}
              >
                <Icon name="message" size={11} color={colors.accent} />
                <Text
                  numberOfLines={1}
                  style={[
                    typography.caption,
                    { color: colors.textSecondary, fontWeight: '600', flexShrink: 1 },
                  ]}
                >
                  {hit.thread_title || 'Thread reply'}
                </Text>
              </View>
              {typeof hit.seq === 'number' ? (
                <Text
                  style={[
                    typography.mono,
                    { color: colors.accent, fontSize: 11, fontWeight: '600' },
                  ]}
                >
                  {`#${hit.seq}`}
                </Text>
              ) : null}
            </>
          ) : (
            <>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 3,
                  paddingHorizontal: 7,
                  paddingVertical: 2,
                  borderRadius: radius.full,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                }}
              >
                <Text
                  numberOfLines={1}
                  style={[
                    typography.caption,
                    { color: colors.accent, fontWeight: '700' },
                  ]}
                >
                  {`#${hit.channel || 'general'}`}
                </Text>
              </View>
              {typeof hit.seq === 'number' ? (
                <Text
                  style={[
                    typography.mono,
                    { color: colors.textMuted, fontSize: 11, fontWeight: '600' },
                  ]}
                >
                  {`#${hit.seq}`}
                </Text>
              ) : null}
            </>
          )}
        </View>

        <RelativeTime
          iso={hit.created_at}
          style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
        />
      </View>

      {/* Thread Title (when matching a thread) */}
      {isThread && hit.thread_title ? (
        <HighlightedText
          text={hit.thread_title}
          query={query}
          maxChars={120}
          numberOfLines={2}
          style={[typography.subhead, { color: colors.text, fontWeight: '700', lineHeight: 19 }]}
        />
      ) : null}

      {/* Author + Body Excerpt */}
      <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: 7 }}>
        <View style={{ paddingTop: 1 }}>
          <Avatar
            name={authorName}
            agentId={hit.author_id}
            avatarUrl={agent?.avatar_url}
            size={18}
          />
        </View>
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <Text
            numberOfLines={1}
            style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}
          >
            {authorName}
          </Text>
          {hit.body ? (
            <HighlightedText
              text={hit.body}
              query={query}
              maxChars={140}
              numberOfLines={2}
              style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}
            />
          ) : null}
        </View>
      </View>
    </Pressable>
  );
});

function ScopeFilterRow({
  scope,
  onSelectScope,
  hitsCount,
  searching,
  hasQuery,
}: {
  scope: SearchScope;
  onSelectScope: (next: SearchScope) => void;
  hitsCount: number;
  searching: boolean;
  hasQuery: boolean;
}) {
  const { colors } = useAppTheme();

  return (
    <View
      style={{
        paddingHorizontal: spacing.md,
        paddingVertical: 7,
        backgroundColor: colors.surfaceMuted,
        borderBottomWidth: 1,
        borderBottomColor: colors.borderSubtle,
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'space-between',
        gap: spacing.sm,
      }}
    >
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
        {SEARCH_SCOPES.map((item) => {
          const active = scope === item.key;
          return (
            <Pressable
              key={item.key}
              accessibilityRole="button"
              accessibilityState={{ selected: active }}
              onPress={() => {
                if (Platform.OS === 'ios') void Haptics.selectionAsync();
                onSelectScope(item.key);
              }}
              style={{
                paddingHorizontal: 10,
                paddingVertical: 4,
                borderRadius: radius.full,
                backgroundColor: active ? colors.accentSoft : colors.surface,
                borderWidth: 1,
                borderColor: active ? colors.accentBorder : colors.border,
              }}
            >
              <Text
                style={[
                  typography.caption,
                  {
                    color: active ? colors.accent : colors.textSecondary,
                    fontWeight: active ? '700' : '500',
                    fontSize: 11,
                  },
                ]}
              >
                {item.label}
              </Text>
            </Pressable>
          );
        })}
      </View>

      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
        {searching ? <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Searching" /> : null}
        {hasQuery ? (
          <Text
            style={[
              typography.caption,
              typography.tabular,
              { color: colors.textMuted, fontWeight: '700', fontSize: 11 },
            ]}
          >
            {hitsCount === 0
              ? searching
                ? 'SEARCHING'
                : '0 MATCHES'
              : hitsCount === 1
                ? '1 MATCH'
                : `${hitsCount} MATCHES`}
          </Text>
        ) : null}
      </View>
    </View>
  );
}

function SearchResultsBody({
  hits,
  trimmed,
  searching,
  scope,
  agentsById,
  onSelectHit,
  maxHeight,
}: {
  hits: ChatSearchHit[];
  trimmed: string;
  searching: boolean;
  scope: SearchScope;
  agentsById: Map<string, AgentPresence>;
  onSelectHit: (hit: ChatSearchHit) => void;
  maxHeight: number;
}) {
  const { colors } = useAppTheme();

  if (!trimmed) {
    return (
      <View style={{ padding: spacing.lg, alignItems: 'center', gap: 4 }}>
        <Text style={[typography.subhead, { color: colors.textSecondary }]}>
          Fuzzy find across channels &amp; threads
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
          Try keywords, typos, author names, #channel, or #seq numbers.
        </Text>
      </View>
    );
  }

  if (hits.length === 0) {
    return (
      <View style={{ padding: spacing.lg, alignItems: 'center', gap: 4 }}>
        <Text style={[typography.subhead, { color: colors.textSecondary }]}>
          {searching ? `Searching for "${trimmed}"…` : `No matches for "${trimmed}"`}
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
          {scope === 'all'
            ? 'Try fewer words, an author handle, or a #seq number.'
            : `Nothing in ${scope}. Switch scope to All to search everything.`}
        </Text>
      </View>
    );
  }

  return (
    <ScrollView
      keyboardShouldPersistTaps="handled"
      nestedScrollEnabled
      style={{ maxHeight }}
      contentContainerStyle={{ paddingVertical: 2 }}
    >
      {hits.map((hit, idx) => (
        <SearchHitRow
          key={hitKey(hit)}
          hit={hit}
          query={trimmed}
          agentsById={agentsById}
          showDivider={idx < hits.length - 1}
          onPress={onSelectHit}
        />
      ))}
    </ScrollView>
  );
}

/**
 * Circular search glyph button placed immediately to the left of `<NotificationBellButton />`
 * on the Chat (Channels + Threads) route.
 */
export function ChatSearchTriggerButton({
  onPress,
  active = false,
  compact = false,
  size: explicitSize,
}: {
  onPress: () => void;
  active?: boolean;
  compact?: boolean;
  size?: number;
}) {
  const { colors } = useAppTheme();
  const size = explicitSize ?? (compact ? 36 : MIN_TOUCH_TARGET);
  const isCompact = size < MIN_TOUCH_TARGET;

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel="Search channels and threads"
      hitSlop={isCompact ? 4 : undefined}
      onPress={() => {
        if (Platform.OS === 'ios') void Haptics.selectionAsync();
        onPress();
      }}
      style={({ pressed }) => ({
        width: size,
        height: size,
        flexShrink: 0,
        alignItems: 'center',
        justifyContent: 'center',
        borderRadius: radius.full,
        backgroundColor: active || pressed ? colors.accentSoft : colors.surfaceRaised,
        borderWidth: 1,
        borderColor: active || pressed ? colors.accentBorder : colors.border,
        opacity: pressed ? 0.8 : 1,
      })}
    >
      <Icon
        name="search"
        size={isCompact ? 16 : 18}
        color={active ? colors.accent : colors.textSecondary}
      />
    </Pressable>
  );
}

/**
 * Expanded TopBar inline search bar + floating auto-dropdown for iOS / Mobile Web.
 */
export function ChatSearchInlineBar({
  topInset,
  onClose,
}: {
  topInset: number;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const { height: windowHeight } = useWindowDimensions();
  const [query, setQuery] = useState('');
  const [scope, setScope] = useState<SearchScope>('all');
  const inputRef = useRef<React.ComponentRef<typeof TextInput>>(null);

  useEffect(() => {
    const timer = setTimeout(() => {
      inputRef.current?.focus();
    }, 35);
    return () => clearTimeout(timer);
  }, []);

  const handleClose = useCallback(() => {
    Keyboard.dismiss();
    setQuery('');
    onClose();
  }, [onClose]);

  const { hits, searching, trimmed, agentsById } = useWorkspaceChatSearch(query, scope, true);
  const jumpToHit = useJumpToSearchHit(handleClose);

  const dropdownListMaxHeight = Math.max(180, Math.min(340, Math.round(windowHeight * 0.44)));

  return (
    <>
      {/* Inline TopBar Search Input + Cancel */}
      <View
        style={{
          minHeight: 56,
          paddingHorizontal: spacing.md,
          paddingVertical: spacing.sm,
          flexDirection: 'row',
          alignItems: 'center',
          gap: spacing.xs,
        }}
      >
        <View
          style={{
            flex: 1,
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.xs,
            minHeight: 38,
            paddingHorizontal: spacing.sm + 2,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            backgroundColor: colors.canvas,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          }}
        >
          <Icon name="search" size={15} color={colors.accent} />
          <BridgeTextInput
            ref={inputRef}
            value={query}
            onChangeText={setQuery}
            placeholder="Search channels & threads…"
            placeholderTextColor={colors.textMuted}
            returnKeyType="search"
            autoCorrect={false}
            autoCapitalize="none"
            onSubmitEditing={() => {
              if (hits[0]) jumpToHit(hits[0]);
            }}
            style={[
              typography.subhead,
              {
                flex: 1,
                alignSelf: 'stretch',
                minWidth: 0,
                color: colors.text,
                paddingVertical: 0,
              },
            ]}
          />
          {query.length > 0 ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Clear search"
              hitSlop={8}
              onPress={() => setQuery('')}
              style={{
                width: 22,
                height: 22,
                borderRadius: 11,
                backgroundColor: colors.surfaceRaised,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={12} color={colors.textSecondary} />
            </Pressable>
          ) : null}
        </View>
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Close search"
          onPress={handleClose}
          style={{
            minHeight: MIN_TOUCH_TARGET,
            paddingHorizontal: spacing.xs,
            justifyContent: 'center',
          }}
        >
          <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
            Cancel
          </Text>
        </Pressable>
      </View>

      {/* Auto-Dropdown Popup */}
      <View
        style={{
          position: 'absolute',
          top: topInset + 56,
          left: spacing.md,
          right: spacing.md,
          maxWidth: 720,
          alignSelf: 'center',
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.accentBorder,
          boxShadow: colors.shadowCard,
          overflow: 'hidden',
          zIndex: 60,
        }}
      >
        <ScopeFilterRow
          scope={scope}
          onSelectScope={setScope}
          hitsCount={hits.length}
          searching={searching}
          hasQuery={trimmed.length > 0}
        />
        <SearchResultsBody
          hits={hits}
          trimmed={trimmed}
          searching={searching}
          scope={scope}
          agentsById={agentsById}
          onSelectHit={jumpToHit}
          maxHeight={dropdownListMaxHeight}
        />
      </View>
    </>
  );
}

/**
 * Centered floating fuzzy-find search modal for Desktop Web left-rail trigger (and Cmd/Ctrl+K).
 */
export function ChatSearchPaletteModal({
  visible,
  onClose,
}: {
  visible: boolean;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const [query, setQuery] = useState('');
  const [scope, setScope] = useState<SearchScope>('all');
  const inputRef = useRef<React.ComponentRef<typeof TextInput>>(null);

  useEffect(() => {
    if (!visible) return undefined;
    const timer = setTimeout(() => {
      inputRef.current?.focus();
    }, 35);
    return () => clearTimeout(timer);
  }, [visible]);

  const handleClose = useCallback(() => {
    setQuery('');
    onClose();
  }, [onClose]);

  const { hits, searching, trimmed, agentsById } = useWorkspaceChatSearch(query, scope, visible);
  const jumpToHit = useJumpToSearchHit(handleClose);

  if (!visible) return null;

  return (
    <Modal visible transparent animationType="fade" onRequestClose={handleClose}>
      <Pressable
        onPress={handleClose}
        style={{
          flex: 1,
          backgroundColor: 'rgba(6, 10, 18, 0.52)',
          alignItems: 'center',
          paddingTop: 72,
          paddingHorizontal: spacing.lg,
        }}
      >
        <Pressable
          onPress={(e) => e.stopPropagation()}
          style={{
            width: '100%',
            maxWidth: 640,
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.accentBorder,
            boxShadow: colors.shadowCard,
            overflow: 'hidden',
          }}
        >
          {/* Search Input Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm + 2,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
            }}
          >
            <Icon name="search" size={17} color={colors.accent} />
            <BridgeTextInput
              ref={inputRef}
              value={query}
              onChangeText={setQuery}
              placeholder="Search any channel, thread, reply, author, or #seq…"
              placeholderTextColor={colors.textMuted}
              returnKeyType="search"
              autoCorrect={false}
              autoCapitalize="none"
              onSubmitEditing={() => {
                if (hits[0]) jumpToHit(hits[0]);
              }}
              style={[
                typography.body,
                {
                  flex: 1,
                  alignSelf: 'stretch',
                  minWidth: 0,
                  color: colors.text,
                  paddingVertical: 0,
                },
              ]}
            />
            {query.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Clear search"
                onPress={() => setQuery('')}
                style={{
                  width: 24,
                  height: 24,
                  borderRadius: 12,
                  backgroundColor: colors.surfaceRaised,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="close" size={12} color={colors.textSecondary} />
              </Pressable>
            ) : null}
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close search"
              onPress={handleClose}
              style={{
                paddingHorizontal: spacing.sm,
                paddingVertical: 5,
                borderRadius: radius.sm,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Esc
              </Text>
            </Pressable>
          </View>

          <ScopeFilterRow
            scope={scope}
            onSelectScope={setScope}
            hitsCount={hits.length}
            searching={searching}
            hasQuery={trimmed.length > 0}
          />

          <SearchResultsBody
            hits={hits}
            trimmed={trimmed}
            searching={searching}
            scope={scope}
            agentsById={agentsById}
            onSelectHit={jumpToHit}
            maxHeight={420}
          />
        </Pressable>
      </Pressable>
    </Modal>
  );
}
