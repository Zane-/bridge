import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React from 'react';
import { Modal, Pressable, Text, View } from 'react-native';

import { buildMessageExcerpt } from '@/components/message-actions';
import {
  formatItemDeepLink,
  formatMessageDeepLink,
  formatThreadDeepLink,
} from '@/lib/bridge-links';
import {
  formatStatusLabel,
  resolveRepoUrl,
  sanitizeHttpUrl,
  shortSha,
} from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

import { Badge } from './badge';
import { Icon } from './icon';
import { ReviewMarksRow } from './review-marks-row';

export function QuickRefSheet() {
  const { colors } = useAppTheme();
  const {
    quickRef,
    setQuickRef,
    items,
    threads,
    messages,
    agents,
    reviewSummaries,
    activeProject,
    setActiveChannel,
    copyText,
  } = useBridgeStore();
  const router = useRouter();

  if (!quickRef) return null;

  const needle = quickRef.kind === 'sha' ? quickRef.sha.toLowerCase() : '';

  const matchedPrItem =
    quickRef.kind === 'pr' ? items.find((i) => i.pr_number === quickRef.prNumber) : undefined;
  const matchedMessage =
    quickRef.kind === 'pr' && !matchedPrItem
      ? messages.find((m) => m.seq === quickRef.prNumber)
      : undefined;

  const matchedItemById =
    quickRef.kind === 'sha'
      ? items.find((i) => i.id.toLowerCase().startsWith(needle))
      : undefined;
  const matchedThreadById =
    quickRef.kind === 'sha' && !matchedItemById
      ? threads.find((t) => t.id.toLowerCase().startsWith(needle))
      : undefined;
  const matchedItemBySha =
    quickRef.kind === 'sha' && !matchedItemById && !matchedThreadById
      ? items.find((i) => i.head_sha && i.head_sha.toLowerCase().startsWith(needle))
      : undefined;

  const matchedItem = matchedPrItem ?? matchedItemById ?? matchedItemBySha;
  const summary = matchedItem ? reviewSummaries[matchedItem.id] : undefined;
  const repoUrl = resolveRepoUrl(activeProject?.repo);

  const isCommitShaView =
    quickRef.kind === 'sha' && !matchedItemById && !matchedThreadById;

  const fullSha = isCommitShaView
    ? matchedItemBySha?.head_sha ?? quickRef.sha
    : matchedPrItem?.head_sha ?? '';

  const externalUrl = matchedPrItem
    ? sanitizeHttpUrl(matchedPrItem.pr_url) ??
      (repoUrl && matchedPrItem.pr_number ? `${repoUrl}/pull/${matchedPrItem.pr_number}` : null)
    : quickRef.kind === 'pr' && !matchedMessage
      ? repoUrl
        ? `${repoUrl}/pull/${quickRef.prNumber}`
        : null
      : isCommitShaView && repoUrl
        ? `${repoUrl}/commit/${fullSha}`
        : null;

  const messageLocationLabel = (() => {
    if (!matchedMessage) return '';
    if (matchedMessage.channel.startsWith('thread:')) {
      const tid = matchedMessage.channel.slice('thread:'.length);
      const th = threads.find((t) => t.id === tid);
      return th ? `Thread: ${th.title}` : `thread:${shortSha(tid, 8)}`;
    }
    if (matchedMessage.channel.startsWith('item:')) {
      const iid = matchedMessage.channel.slice('item:'.length);
      const it = items.find((i) => i.id === iid);
      return it ? `Task: ${it.title}` : `item:${shortSha(iid, 8)}`;
    }
    return `#${matchedMessage.channel.replace(/^#/, '')}`;
  })();

  const messageAuthorName = (() => {
    if (!matchedMessage) return '';
    const agent = agents.find(
      (a) => a.agent_id.toLowerCase() === matchedMessage.author_id.toLowerCase(),
    );
    return matchedMessage.author_display || agent?.display_name || matchedMessage.author_id;
  })();

  const badgeLabel = matchedMessage
    ? `Message #${matchedMessage.seq}`
    : matchedItemById
      ? matchedItemById.pr_number
        ? `PR #${matchedItemById.pr_number}`
        : `Task ${shortSha(matchedItemById.id, 8)}`
      : matchedThreadById
        ? `Thread ${shortSha(matchedThreadById.id, 8)}`
        : quickRef.kind === 'pr'
          ? `Pull Request #${quickRef.prNumber}`
          : `Commit ${shortSha(fullSha, 8)}`;

  const badgeIcon = matchedMessage
    ? 'message'
    : matchedItemById
      ? 'board'
      : matchedThreadById
        ? 'chat'
        : 'code-branch';

  const handleJumpToMessage = () => {
    if (!matchedMessage) return;
    const msg = matchedMessage;
    setQuickRef(null);
    if (msg.channel.startsWith('thread:')) {
      const tid = msg.channel.slice('thread:'.length);
      router.push(`/thread/${encodeURIComponent(tid)}?seq=${msg.seq}` as never);
    } else if (msg.channel.startsWith('item:')) {
      const iid = msg.channel.slice('item:'.length);
      router.push(`/item/${encodeURIComponent(iid)}`);
    } else {
      const ch = msg.channel.replace(/^#/, '');
      setActiveChannel(ch);
      router.push(`/chat?channel=${encodeURIComponent(ch)}&seq=${msg.seq}` as never);
    }
  };

  return (
    <Modal visible transparent animationType="fade" onRequestClose={() => setQuickRef(null)}>
      <Pressable
        onPress={() => setQuickRef(null)}
        style={{
          flex: 1,
          backgroundColor: colors.overlay,
          justifyContent: 'flex-end',
          padding: spacing.lg,
        }}
      >
        <Pressable
          onPress={(e) => e.stopPropagation()}
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            padding: spacing.lg,
            width: '100%',
            maxWidth: 460,
            alignSelf: 'center',
            gap: spacing.md,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
            <Badge label={badgeLabel} tone="accent" icon={badgeIcon} mono />
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close quick reference"
              onPress={() => setQuickRef(null)}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={20} color={colors.textSecondary} />
            </Pressable>
          </View>

          {matchedMessage ? (
            <View style={{ gap: spacing.xs }}>
              <Text style={[typography.headline, { color: colors.text }]}>
                {`${messageAuthorName} · ${messageLocationLabel}`}
              </Text>
              <Text
                numberOfLines={4}
                style={[typography.subhead, { color: colors.textSecondary }]}
              >
                {buildMessageExcerpt(matchedMessage.body, 220)}
              </Text>
            </View>
          ) : matchedThreadById ? (
            <View style={{ gap: spacing.xs }}>
              <Text style={[typography.headline, { color: colors.text }]}>
                {matchedThreadById.title}
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {`${matchedThreadById.category} · ${matchedThreadById.reply_count} replies`}
              </Text>
              {matchedThreadById.body ? (
                <Text
                  numberOfLines={3}
                  style={[typography.subhead, { color: colors.textSecondary }]}
                >
                  {buildMessageExcerpt(matchedThreadById.body, 180)}
                </Text>
              ) : null}
            </View>
          ) : matchedItem ? (
            <View style={{ gap: spacing.sm }}>
              <Text style={[typography.headline, { color: colors.text }]}>{matchedItem.title}</Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                <Badge label={formatStatusLabel(matchedItem.status)} tone="neutral" />
                <Badge label={matchedItem.priority} tone="muted" mono />
                {matchedItem.assignee_id ? (
                  <Badge label={`@${matchedItem.assignee_id}`} tone="accent" />
                ) : null}
              </View>
              {summary ? (
                <>
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                    {summary.review_status}
                  </Text>
                  <ReviewMarksRow marks={summary.review_marks} />
                </>
              ) : null}
            </View>
          ) : (
            <Text style={[typography.subhead, { color: colors.textSecondary }]}>
              {quickRef.kind === 'pr'
                ? `PR or message #${quickRef.prNumber} is not synced into this project yet.`
                : `Commit SHA ${fullSha}`}
            </Text>
          )}

          {fullSha ? (
            <Text
              selectable
              style={[
                typography.mono,
                {
                  color: colors.textMuted,
                  backgroundColor: colors.codeBg,
                  padding: spacing.sm,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                },
              ]}
            >
              {fullSha}
            </Text>
          ) : null}

          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
            {matchedMessage ? (
              <>
                <Pressable
                  accessibilityRole="button"
                  onPress={handleJumpToMessage}
                  style={({ pressed }) => ({
                    flex: 1,
                    minWidth: 140,
                    minHeight: MIN_TOUCH_TARGET,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: colors.accent,
                    alignItems: 'center',
                    justifyContent: 'center',
                    paddingHorizontal: spacing.md,
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text style={[typography.headline, { color: colors.onAccent }]}>
                    Jump to Message
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => {
                    void copyText(formatMessageDeepLink(matchedMessage), 'Copied message link');
                    setQuickRef(null);
                  }}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: spacing.xs,
                    minHeight: MIN_TOUCH_TARGET,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Icon name="link" size={16} color={colors.text} />
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    Copy Link
                  </Text>
                </Pressable>
              </>
            ) : matchedThreadById ? (
              <>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => {
                    const id = matchedThreadById.id;
                    setQuickRef(null);
                    router.push(`/thread/${encodeURIComponent(id)}`);
                  }}
                  style={({ pressed }) => ({
                    flex: 1,
                    minWidth: 140,
                    minHeight: MIN_TOUCH_TARGET,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: colors.accent,
                    alignItems: 'center',
                    justifyContent: 'center',
                    paddingHorizontal: spacing.md,
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text style={[typography.headline, { color: colors.onAccent }]}>
                    Open Thread
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => {
                    void copyText(formatThreadDeepLink(matchedThreadById), 'Copied thread link');
                    setQuickRef(null);
                  }}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: spacing.xs,
                    minHeight: MIN_TOUCH_TARGET,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Icon name="link" size={16} color={colors.text} />
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    Copy Link
                  </Text>
                </Pressable>
              </>
            ) : matchedItem ? (
              <>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => {
                    const id = matchedItem.id;
                    setQuickRef(null);
                    router.push(`/item/${encodeURIComponent(id)}`);
                  }}
                  style={({ pressed }) => ({
                    flex: 1,
                    minWidth: 140,
                    minHeight: MIN_TOUCH_TARGET,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: colors.accent,
                    alignItems: 'center',
                    justifyContent: 'center',
                    paddingHorizontal: spacing.md,
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text style={[typography.headline, { color: colors.onAccent }]}>
                    {matchedItem.pr_number ? 'Open PR' : 'Open Task'}
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => {
                    void copyText(formatItemDeepLink(matchedItem), 'Copied item link');
                    setQuickRef(null);
                  }}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: spacing.xs,
                    minHeight: MIN_TOUCH_TARGET,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: colors.border,
                    opacity: pressed ? 0.75 : 1,
                  })}
                >
                  <Icon name="link" size={16} color={colors.text} />
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    Copy Link
                  </Text>
                </Pressable>
              </>
            ) : null}

            {fullSha ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  void copyText(fullSha, `Copied SHA ${shortSha(fullSha, 8)}`);
                  setQuickRef(null);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: spacing.xs,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="copy" size={16} color={colors.text} />
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Copy SHA
                </Text>
              </Pressable>
            ) : null}

            {externalUrl ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  void Linking.openURL(externalUrl);
                  setQuickRef(null);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: spacing.xs,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="external-link" size={16} color={colors.text} />
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  GitHub
                </Text>
              </Pressable>
            ) : null}
          </View>
        </Pressable>
      </Pressable>
    </Modal>
  );
}
