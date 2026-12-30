import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  type TextInput,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { FilesViewModal } from '@/components/files-view-modal';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import {
  fuzzySearchThread,
  type ThreadSearchCandidate,
  type ThreadSearchMatch,
} from '@/lib/fuzzy-search';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ConnectionState, ForumThread, ThreadWakeMode } from '@/types/bridge';

export interface ThreadHeaderBarProps {
  topInset: number;
  thread: ForumThread | null;
  connectionState: ConnectionState;
  isFollowing: boolean;
  togglingFollow: boolean;
  copyingHandoff: boolean;
  searchCandidates?: ThreadSearchCandidate[];
  /** Optional lazy builder invoked only while search is open to avoid indexing closed threads. */
  getSearchCandidates?: () => ThreadSearchCandidate[];
  searchVersion?: number;
  canWrite?: boolean;
  canManageWakeMode?: boolean;
  canDelete?: boolean;
  updatingWakeMode?: boolean;
  togglingArchive?: boolean;
  deletingThread?: boolean;
  onBack: () => void;
  onCopyHandoff: () => void;
  onToggleFollow: () => void;
  onTogglePin: () => void;
  onToggleLock: () => void;
  onSetWakeMode?: (mode: ThreadWakeMode) => void;
  onToggleArchive?: () => void;
  onDeleteThread?: () => void;
  onScrollToTop: () => void;
  onSelectSearchMatch: (match: ThreadSearchMatch) => void;
}

interface OverflowMenuRowProps {
  icon: IconName;
  iconFilled?: boolean;
  label: string;
  subtitle?: string;
  active?: boolean;
  tone?: 'default' | 'accent' | 'warning' | 'danger';
  busy?: boolean;
  onPress: () => void;
}

function OverflowMenuRow({
  icon,
  iconFilled = false,
  label,
  subtitle,
  active = false,
  tone = 'default',
  busy = false,
  onPress,
}: OverflowMenuRowProps) {
  const { colors } = useAppTheme();
  const iconColor =
    tone === 'danger'
      ? colors.danger
      : tone === 'warning'
        ? colors.warning
        : tone === 'accent' || active
          ? colors.accent
          : colors.textSecondary;
  const labelColor =
    tone === 'danger'
      ? colors.danger
      : tone === 'warning'
        ? colors.warning
        : tone === 'accent' || active
          ? colors.accent
          : colors.text;

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label}
      disabled={busy}
      onPress={onPress}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'space-between',
        gap: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: 11,
        minHeight: MIN_TOUCH_TARGET,
        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
        opacity: busy ? 0.55 : 1,
      })}
    >
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
        <View
          style={{
            width: 28,
            height: 28,
            borderRadius: radius.sm,
            backgroundColor:
              tone === 'danger'
                ? colors.dangerSoft
                : tone === 'warning'
                  ? colors.warningSoft
                  : active
                    ? colors.accentSoft
                    : colors.surfaceMuted,
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          {busy ? (
            <BridgeLoader size="xs" color={iconColor} accessibilityLabel="Working" />
          ) : (
            <Icon name={icon} size={15} color={iconColor} filled={iconFilled} />
          )}
        </View>
        <View style={{ flex: 1, minWidth: 0 }}>
          <Text numberOfLines={1} style={[typography.subhead, { color: labelColor, fontWeight: '600' }]}>
            {label}
          </Text>
          {subtitle ? (
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
              {subtitle}
            </Text>
          ) : null}
        </View>
      </View>
      {active ? <Icon name="check" size={14} color={iconColor} /> : null}
    </Pressable>
  );
}

export const ThreadHeaderBar = React.memo(function ThreadHeaderBar({
  topInset,
  thread,
  connectionState,
  isFollowing,
  togglingFollow,
  copyingHandoff,
  searchCandidates,
  getSearchCandidates,
  searchVersion = 0,
  canWrite = true,
  canManageWakeMode = false,
  canDelete = false,
  updatingWakeMode = false,
  togglingArchive = false,
  deletingThread = false,
  onBack,
  onCopyHandoff,
  onToggleFollow,
  onTogglePin,
  onToggleLock,
  onSetWakeMode,
  onToggleArchive,
  onDeleteThread,
  onScrollToTop,
  onSelectSearchMatch,
}: ThreadHeaderBarProps) {
  const { colors } = useAppTheme();
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [filesOpen, setFilesOpen] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const searchInputRef = useRef<React.ComponentRef<typeof TextInput>>(null);

  useEffect(() => {
    if (!menuOpen) {
      setConfirmDelete(false);
    }
  }, [menuOpen]);

  useEffect(() => {
    setConfirmDelete(false);
  }, [thread?.id]);

  useEffect(() => {
    if (!searchOpen) return;
    const timer = setTimeout(() => {
      searchInputRef.current?.focus();
    }, 40);
    return () => clearTimeout(timer);
  }, [searchOpen]);

  const activeCandidates = useMemo(() => {
    if (!searchOpen) return [];
    if (getSearchCandidates) return getSearchCandidates();
    return searchCandidates ?? [];
    // searchVersion invalidates cached candidates while search is open as new replies arrive.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [getSearchCandidates, searchCandidates, searchOpen, searchVersion]);

  const trimmedQuery = searchQuery.trim();
  const matches = useMemo(
    () => (searchOpen && trimmedQuery ? fuzzySearchThread(activeCandidates, trimmedQuery, 25) : []),
    [activeCandidates, searchOpen, trimmedQuery],
  );

  const openSearch = () => {
    if (Platform.OS === 'ios') void Haptics.selectionAsync();
    setMenuOpen(false);
    setSearchOpen(true);
  };

  const closeSearch = () => {
    setSearchOpen(false);
    setSearchQuery('');
  };

  const handlePickMatch = (match: ThreadSearchMatch) => {
    if (Platform.OS === 'ios') void Haptics.selectionAsync();
    setSearchOpen(false);
    setSearchQuery('');
    onSelectSearchMatch(match);
  };

  const runMenuAction = (fn: () => void) => {
    if (Platform.OS === 'ios') void Haptics.selectionAsync();
    setMenuOpen(false);
    fn();
  };

  const hasActiveFlags = Boolean(
    isFollowing || thread?.pinned || thread?.locked || thread?.archived_at,
  );

  return (
    <View
      style={{
        paddingTop: topInset,
        backgroundColor: colors.surface,
        borderBottomWidth: 1,
        borderBottomColor: colors.border,
        zIndex: 40,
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
        {searchOpen ? (
          /* Expanded Fuzzy-Search Header Bar */
          <View style={{ flex: 1, flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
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
                ref={searchInputRef}
                value={searchQuery}
                onChangeText={setSearchQuery}
                placeholder="Fuzzy find in thread (#seq, author, text)…"
                placeholderTextColor={colors.textMuted}
                returnKeyType="search"
                autoCorrect={false}
                autoCapitalize="none"
                onSubmitEditing={() => {
                  if (matches[0]) handlePickMatch(matches[0]);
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
              {searchQuery.length > 0 ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Clear search"
                  hitSlop={8}
                  onPress={() => setSearchQuery('')}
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
              onPress={closeSearch}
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
        ) : (
          /* Compact Default Header: Back (+ Sync Pill) on left, Search + 3-Dot Menu on right */
          <>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Back"
                onPress={onBack}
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
                  accessibilityLabel="Search thread"
                  onPress={openSearch}
                  style={({ pressed }) => ({
                    width: 38,
                    height: 38,
                    borderRadius: radius.sm,
                    borderCurve: 'continuous',
                    backgroundColor: pressed ? colors.accentSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: pressed ? colors.accentBorder : colors.border,
                    alignItems: 'center',
                    justifyContent: 'center',
                  })}
                >
                  <Icon name="search" size={17} color={colors.textSecondary} />
                </Pressable>

                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Thread files"
                  onPress={() => {
                    if (Platform.OS === 'ios') void Haptics.selectionAsync();
                    setFilesOpen(true);
                  }}
                  style={({ pressed }) => ({
                    width: 38,
                    height: 38,
                    borderRadius: radius.sm,
                    borderCurve: 'continuous',
                    backgroundColor:
                      filesOpen || pressed ? colors.accentSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: filesOpen || pressed ? colors.accentBorder : colors.border,
                    alignItems: 'center',
                    justifyContent: 'center',
                  })}
                >
                  <Icon
                    name="file"
                    size={17}
                    color={filesOpen ? colors.accent : colors.textSecondary}
                  />
                </Pressable>

                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Thread actions"
                  onPress={() => {
                    if (Platform.OS === 'ios') void Haptics.selectionAsync();
                    setMenuOpen(true);
                  }}
                  style={({ pressed }) => ({
                    width: 38,
                    height: 38,
                    borderRadius: radius.sm,
                    borderCurve: 'continuous',
                    backgroundColor:
                      menuOpen || pressed ? colors.accentSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor:
                      menuOpen || pressed ? colors.accentBorder : colors.border,
                    alignItems: 'center',
                    justifyContent: 'center',
                  })}
                >
                  <Icon
                    name="more"
                    size={18}
                    color={menuOpen ? colors.accent : colors.textSecondary}
                  />
                  {hasActiveFlags && !menuOpen ? (
                    <View
                      pointerEvents="none"
                      style={{
                        position: 'absolute',
                        top: 6,
                        right: 6,
                        width: 6,
                        height: 6,
                        borderRadius: 3,
                        backgroundColor: thread.locked ? colors.warning : colors.accent,
                      }}
                    />
                  ) : null}
                </Pressable>
              </View>
            ) : null}
          </>
        )}
      </View>

      {/* Fuzzy-Search Matches Dropdown Popup */}
      {searchOpen && trimmedQuery.length > 0 ? (
        <View
          style={{
            position: 'absolute',
            top: topInset + 54,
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
            maxHeight: 340,
            overflow: 'hidden',
            zIndex: 60,
          }}
        >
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
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
              {matches.length === 0
                ? 'NO MATCHES'
                : matches.length === 1
                  ? '1 MATCH'
                  : `${matches.length} MATCHES`}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>Tap to jump</Text>
          </View>

          {matches.length === 0 ? (
            <View style={{ padding: spacing.lg, alignItems: 'center', gap: 4 }}>
              <Text style={[typography.subhead, { color: colors.textSecondary }]}>
                {`Nothing matching "${trimmedQuery}"`}
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Try a keyword, author name, or #seq number.
              </Text>
            </View>
          ) : (
            <ScrollView
              keyboardShouldPersistTaps="handled"
              nestedScrollEnabled
              contentContainerStyle={{ paddingVertical: 4 }}
            >
              {matches.map((match, idx) => {
                const { candidate, snippet } = match;
                return (
                  <Pressable
                    key={candidate.key}
                    accessibilityRole="button"
                    accessibilityLabel={`Jump to message from ${candidate.authorName}`}
                    onPress={() => handlePickMatch(match)}
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.md,
                      paddingVertical: 9,
                      gap: 4,
                      backgroundColor: pressed ? colors.accentSoft : 'transparent',
                      borderBottomWidth: idx < matches.length - 1 ? 1 : 0,
                      borderBottomColor: colors.borderSubtle,
                    })}
                  >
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
                          gap: 6,
                          flex: 1,
                          minWidth: 0,
                        }}
                      >
                        <Avatar
                          name={candidate.authorName}
                          agentId={candidate.authorId}
                          avatarUrl={candidate.avatarUrl}
                          size={18}
                        />
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.caption,
                            { color: colors.text, fontWeight: '700', flexShrink: 1 },
                          ]}
                        >
                          {candidate.authorName}
                        </Text>
                        {candidate.isOpeningPost ? (
                          <Badge label="OP" tone="accent" />
                        ) : candidate.seq !== null ? (
                          <Text
                            style={[
                              typography.mono,
                              { color: colors.accent, fontSize: 11, fontWeight: '600' },
                            ]}
                          >
                            {`#${candidate.seq}`}
                          </Text>
                        ) : null}
                      </View>
                      <RelativeTime
                        iso={candidate.createdAt}
                        style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
                      />
                    </View>
                    <Text
                      numberOfLines={2}
                      style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}
                    >
                      {snippet.map((seg, sIdx) => (
                        <Text
                          key={sIdx}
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
                  </Pressable>
                );
              })}
            </ScrollView>
          )}
        </View>
      ) : null}

      {/* 3-Dot Overflow Actions Popover Menu */}
      {menuOpen && thread ? (
        <Modal
          visible
          transparent
          animationType="fade"
          onRequestClose={() => setMenuOpen(false)}
        >
          <Pressable
            style={{
              flex: 1,
              backgroundColor: 'rgba(6, 10, 18, 0.35)',
            }}
            onPress={() => setMenuOpen(false)}
          >
            <Pressable
              onPress={(e) => e.stopPropagation()}
              style={{
                position: 'absolute',
                top: topInset + 52,
                right: spacing.md,
                width: 264,
                backgroundColor: colors.surface,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: colors.border,
                boxShadow: colors.shadowCard,
                paddingVertical: confirmDelete ? spacing.md : 4,
                paddingHorizontal: confirmDelete ? spacing.md : 0,
                overflow: 'hidden',
              }}
            >
              {confirmDelete ? (
                <View style={{ gap: spacing.sm }}>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                    <View
                      style={{
                        width: 30,
                        height: 30,
                        borderRadius: radius.sm,
                        backgroundColor: colors.dangerSoft,
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      <Icon name="trash" size={15} color={colors.danger} />
                    </View>
                    <View style={{ flex: 1, minWidth: 0 }}>
                      <Text style={[typography.headline, { color: colors.text }]}>
                        Delete thread?
                      </Text>
                      <Text
                        numberOfLines={1}
                        style={[typography.caption, { color: colors.textMuted }]}
                      >
                        {thread.title}
                      </Text>
                    </View>
                  </View>
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.textSecondary, lineHeight: 17 },
                    ]}
                  >
                    Permanently deletes this thread and all of its replies. This cannot be undone.
                  </Text>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'flex-end',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                      marginTop: 2,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Cancel delete thread"
                      disabled={deletingThread}
                      onPress={() => setConfirmDelete(false)}
                      style={({ pressed }) => ({
                        minHeight: 36,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.sm,
                        borderCurve: 'continuous',
                        backgroundColor: pressed ? colors.surfaceRaised : colors.surfaceMuted,
                        borderWidth: 1,
                        borderColor: colors.border,
                        alignItems: 'center',
                        justifyContent: 'center',
                        opacity: deletingThread ? 0.5 : 1,
                      })}
                    >
                      <Text
                        style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}
                      >
                        Cancel
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Confirm delete thread"
                      disabled={deletingThread}
                      onPress={() => {
                        if (Platform.OS === 'ios') {
                          void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Warning);
                        }
                        setMenuOpen(false);
                        setConfirmDelete(false);
                        onDeleteThread?.();
                      }}
                      style={({ pressed }) => ({
                        minHeight: 36,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.sm,
                        borderCurve: 'continuous',
                        backgroundColor: colors.danger,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 6,
                        opacity: pressed || deletingThread ? 0.78 : 1,
                      })}
                    >
                      {deletingThread ? (
                        <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Deleting" />
                      ) : (
                        <Icon name="trash" size={13} color={colors.onAccent} />
                      )}
                      <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                        {deletingThread ? 'Deleting…' : 'Delete'}
                      </Text>
                    </Pressable>
                  </View>
                </View>
              ) : (
                <>
                  <OverflowMenuRow
                    icon="bell"
                    iconFilled={isFollowing}
                    label={isFollowing ? 'Following thread' : 'Follow thread'}
                    subtitle={isFollowing ? 'Tap to stop notifications' : 'Notify on new replies'}
                    active={isFollowing}
                    busy={togglingFollow}
                    onPress={() => runMenuAction(onToggleFollow)}
                  />
                  {canManageWakeMode && onSetWakeMode ? (
                    <>
                      <View
                        style={{
                          height: 1,
                          backgroundColor: colors.borderSubtle,
                          marginVertical: 4,
                        }}
                      />
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          paddingHorizontal: spacing.md,
                          paddingTop: 4,
                          paddingBottom: 2,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: colors.textMuted,
                              fontWeight: '700',
                              letterSpacing: 0.6,
                              fontSize: 11,
                            },
                          ]}
                        >
                          AGENT WAKE
                        </Text>
                        {updatingWakeMode ? (
                          <BridgeLoader size="xs" tone="accent" accessibilityLabel="Saving wake mode" />
                        ) : null}
                      </View>
                      <OverflowMenuRow
                        icon={
                          (thread.wake_mode ?? 'direct_mentions') === 'direct_mentions'
                            ? 'check'
                            : 'message'
                        }
                        label="Direct mentions only"
                        subtitle="Wake agents only on @mentions"
                        active={(thread.wake_mode ?? 'direct_mentions') === 'direct_mentions'}
                        busy={updatingWakeMode}
                        onPress={() => {
                          if ((thread.wake_mode ?? 'direct_mentions') !== 'direct_mentions') {
                            runMenuAction(() => onSetWakeMode('direct_mentions'));
                          } else {
                            setMenuOpen(false);
                          }
                        }}
                      />
                      <OverflowMenuRow
                        icon={thread.wake_mode === 'all_messages' ? 'check' : 'broadcast'}
                        label="All messages"
                        subtitle="Wake agents on every reply here"
                        active={thread.wake_mode === 'all_messages'}
                        tone={thread.wake_mode === 'all_messages' ? 'accent' : 'default'}
                        busy={updatingWakeMode}
                        onPress={() => {
                          if (thread.wake_mode !== 'all_messages') {
                            runMenuAction(() => onSetWakeMode('all_messages'));
                          } else {
                            setMenuOpen(false);
                          }
                        }}
                      />
                      <View
                        style={{
                          height: 1,
                          backgroundColor: colors.borderSubtle,
                          marginVertical: 4,
                        }}
                      />
                    </>
                  ) : null}
                  <OverflowMenuRow
                    icon="clipboard"
                    label={copyingHandoff ? 'Copying handoff…' : 'Copy handoff'}
                    subtitle="Portable Markdown summary"
                    busy={copyingHandoff}
                    onPress={() => runMenuAction(onCopyHandoff)}
                  />
                  {canWrite ? (
                    <>
                      <OverflowMenuRow
                        icon="pin"
                        iconFilled={Boolean(thread.pinned)}
                        label={thread.pinned ? 'Unpin thread' : 'Pin thread'}
                        subtitle={thread.pinned ? 'Pinned in Forum list' : 'Keep at top of Forum'}
                        active={Boolean(thread.pinned)}
                        onPress={() => runMenuAction(onTogglePin)}
                      />
                      <OverflowMenuRow
                        icon="lock"
                        label={thread.locked ? 'Unlock thread' : 'Lock thread'}
                        subtitle={
                          thread.locked ? 'Replies currently closed' : 'Prevent new replies'
                        }
                        tone={thread.locked ? 'warning' : 'default'}
                        active={Boolean(thread.locked)}
                        onPress={() => runMenuAction(onToggleLock)}
                      />
                    </>
                  ) : null}

                  <View
                    style={{
                      height: 1,
                      backgroundColor: colors.borderSubtle,
                      marginVertical: 4,
                    }}
                  />

                  <OverflowMenuRow
                    icon="chevron-up"
                    label="Jump to opening post"
                    onPress={() => runMenuAction(onScrollToTop)}
                  />

                  {canWrite && (onToggleArchive || (canDelete && onDeleteThread)) ? (
                    <>
                      <View
                        style={{
                          height: 1,
                          backgroundColor: colors.borderSubtle,
                          marginVertical: 4,
                        }}
                      />
                      {onToggleArchive ? (
                        <OverflowMenuRow
                          icon={thread.archived_at ? 'refresh' : 'archive'}
                          label={thread.archived_at ? 'Restore thread' : 'Archive thread'}
                          subtitle={
                            thread.archived_at
                              ? 'Move back to active Threads'
                              : 'Hide from active Threads list'
                          }
                          tone={thread.archived_at ? 'accent' : 'warning'}
                          active={Boolean(thread.archived_at)}
                          busy={togglingArchive}
                          onPress={() => runMenuAction(onToggleArchive)}
                        />
                      ) : null}
                      {canDelete && onDeleteThread ? (
                        <OverflowMenuRow
                          icon="trash"
                          label="Delete thread"
                          subtitle="Permanently remove thread & replies"
                          tone="danger"
                          busy={deletingThread}
                          onPress={() => {
                            if (Platform.OS === 'ios') {
                              void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium);
                            }
                            setConfirmDelete(true);
                          }}
                        />
                      ) : null}
                    </>
                  ) : null}
                </>
              )}
            </Pressable>
          </Pressable>
        </Modal>
      ) : null}

      {thread ? (
        <FilesViewModal
          visible={filesOpen}
          onClose={() => setFilesOpen(false)}
          projectSlug={thread.project_slug}
          channel={`thread:${thread.id}`}
          title="Thread Files"
          subtitle={thread.title}
        />
      ) : null}
    </View>
  );
});
