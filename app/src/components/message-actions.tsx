import * as Haptics from 'expo-haptics';
import React, { useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Message } from '@/types/bridge';

/**
 * Extracts a clean single-paragraph plain snippet from a message body (stripping prior `>` quotes).
 */
export function buildMessageExcerpt(body: string, maxLen = 160): string {
  const nonQuoteLines = body
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0 && !l.startsWith('>'));
  const raw = (nonQuoteLines.length > 0 ? nonQuoteLines.join(' ') : body.trim()).replace(
    /\s+/g,
    ' ',
  );
  if (raw.length <= maxLen) return raw;
  return `${raw.slice(0, maxLen - 1).trimEnd()}…`;
}

/**
 * Formats a Markdown blockquote suitable for inserting into a Bridge message composer.
 */
export function buildQuoteMarkdown(displayName: string, body: string): string {
  const excerpt = buildMessageExcerpt(body, 220);
  return `> **${displayName}:** ${excerpt}\n\n`;
}

export interface MessageActionsProps {
  pinned?: boolean;
  pinBusy?: boolean;
  onQuote: () => void;
  onReply?: () => void;
  onCopyLink?: () => void;
  onTogglePin?: () => void;
}

export const MessageActions = React.memo(function MessageActions({
  pinned = false,
  pinBusy = false,
  onQuote,
  onReply,
  onCopyLink,
  onTogglePin,
}: MessageActionsProps) {
  const { colors } = useAppTheme();

  const triggerHaptic = () => {
    if (Platform.OS === 'ios') {
      void Haptics.selectionAsync();
    }
  };

  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'flex-end',
        alignSelf: 'flex-end',
        gap: 4,
      }}
    >
      <Pressable
        accessibilityRole="button"
        accessibilityLabel="Quote message"
        hitSlop={6}
        onPress={() => {
          triggerHaptic();
          onQuote();
        }}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          gap: 4,
          paddingHorizontal: 8,
          paddingVertical: 4,
          minHeight: 28,
          borderRadius: radius.sm,
          borderCurve: 'continuous',
          backgroundColor: pressed ? colors.accentSoft : colors.surfaceMuted,
          borderWidth: 1,
          borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
        })}
      >
        <Icon name="quote" size={12} color={colors.textSecondary} />
        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '500' }]}>
          Quote
        </Text>
      </Pressable>

      {onReply ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Reply to message"
          hitSlop={6}
          onPress={() => {
            triggerHaptic();
            onReply();
          }}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: 8,
            paddingVertical: 4,
            minHeight: 28,
            borderRadius: radius.sm,
            borderCurve: 'continuous',
            backgroundColor: pressed ? colors.accentSoft : colors.surfaceMuted,
            borderWidth: 1,
            borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
          })}
        >
          <Icon name="reply" size={12} color={colors.textSecondary} />
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '500' }]}>
            Reply
          </Text>
        </Pressable>
      ) : null}

      {onCopyLink ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Copy link to message"
          hitSlop={6}
          onPress={() => {
            triggerHaptic();
            onCopyLink();
          }}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: 8,
            paddingVertical: 4,
            minHeight: 28,
            borderRadius: radius.sm,
            borderCurve: 'continuous',
            backgroundColor: pressed ? colors.accentSoft : colors.surfaceMuted,
            borderWidth: 1,
            borderColor: pressed ? colors.accentBorder : colors.borderSubtle,
          })}
        >
          <Icon name="link" size={12} color={colors.textSecondary} />
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '500' }]}>
            Link
          </Text>
        </Pressable>
      ) : null}

      {onTogglePin ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={pinned ? 'Unpin message' : 'Pin message'}
          disabled={pinBusy}
          hitSlop={6}
          onPress={() => onTogglePin()}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            paddingHorizontal: 8,
            paddingVertical: 4,
            minHeight: 28,
            borderRadius: radius.sm,
            borderCurve: 'continuous',
            backgroundColor: pinned
              ? colors.accentSoft
              : pressed
                ? colors.accentSoft
                : colors.surfaceMuted,
            borderWidth: 1,
            borderColor: pinned
              ? colors.accentBorder
              : pressed
                ? colors.accentBorder
                : colors.borderSubtle,
            opacity: pinBusy ? 0.55 : 1,
          })}
        >
          {pinBusy ? (
            <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Updating pin" />
          ) : (
            <Icon
              name="pin"
              size={12}
              filled={pinned}
              color={pinned ? colors.accent : colors.textSecondary}
            />
          )}
          <Text
            style={[
              typography.caption,
              {
                color: pinned ? colors.accent : colors.textSecondary,
                fontWeight: pinned ? '600' : '500',
              },
            ]}
          >
            {pinned ? 'Pinned' : 'Pin'}
          </Text>
        </Pressable>
      ) : null}
    </View>
  );
});

export interface PinnedMessagesBarProps {
  messages: Message[];
  resolveName: (msg: Message) => string;
  onUnpin: (msg: Message) => void;
}

export const PinnedMessagesBar = React.memo(function PinnedMessagesBar({
  messages,
  resolveName,
  onUnpin,
}: PinnedMessagesBarProps) {
  const { colors } = useAppTheme();
  const [expanded, setExpanded] = useState(false);

  if (messages.length === 0) return null;

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderBottomWidth: 1,
        borderBottomColor: colors.border,
      }}
    >
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`${messages.length} pinned messages`}
        onPress={() => setExpanded((prev) => !prev)}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          paddingHorizontal: spacing.lg,
          paddingVertical: 8,
          backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
        })}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Icon name="pin" size={13} filled color={colors.accent} />
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
            {`${messages.length} pinned`}
          </Text>
          {!expanded ? (
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}>
              {`· ${resolveName(messages[messages.length - 1]!)}: ${buildMessageExcerpt(messages[messages.length - 1]!.body, 90)}`}
            </Text>
          ) : null}
        </View>
        <Icon
          name={expanded ? 'chevron-down' : 'chevron-right'}
          size={14}
          color={colors.textMuted}
        />
      </Pressable>

      {expanded ? (
        <View
          style={{
            paddingHorizontal: spacing.lg,
            paddingBottom: spacing.sm,
            gap: spacing.xs,
          }}
        >
          {messages.map((msg) => (
            <View
              key={msg.seq}
              style={{
                backgroundColor: colors.surfaceRaised,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                flexDirection: 'row',
                alignItems: 'flex-start',
                justifyContent: 'space-between',
                gap: spacing.sm,
              }}
            >
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4, flexWrap: 'wrap' }}>
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    {resolveName(msg)}
                  </Text>
                  <RelativeTime
                    iso={msg.created_at}
                    prefix="· "
                    style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
                  />
                </View>
                <Text numberOfLines={3} style={[typography.caption, { color: colors.textSecondary }]}>
                  {buildMessageExcerpt(msg.body, 220)}
                </Text>
              </View>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Unpin message"
                hitSlop={8}
                onPress={() => onUnpin(msg)}
                style={{ padding: 4 }}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            </View>
          ))}
        </View>
      ) : null}
    </View>
  );
});
