import React, { useCallback } from 'react';
import { StyleSheet, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { CopyIconButton } from '@/components/copy-button';
import { MessageActions } from '@/components/message-actions';
import { ReadReceiptsStack } from '@/components/read-receipts';
import { RelativeTime } from '@/components/relative-time';
import { RichText } from '@/components/rich-text';
import { formatMessageDeepLink } from '@/lib/bridge-links';
import { formatSourceLabel } from '@/lib/format';
import { useBridgeMedia } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, Message } from '@/types/bridge';

export interface MessageRowProps {
  item: Message;
  displayName: string;
  avatarUrl?: string | null;
  online?: boolean;
  agentsById: Map<string, AgentPresence>;
  pinBusy: boolean;
  variant?: 'stream' | 'card';
  foldLong?: boolean;
  highlighted?: boolean;
  onQuote: (msg: Message) => void;
  onReply: (msg: Message) => void;
  onTogglePin: (msg: Message) => void;
}

const styles = StyleSheet.create({
  streamRow: {
    paddingHorizontal: spacing.lg,
    paddingVertical: spacing.md,
    borderBottomWidth: 1,
    flexDirection: 'row',
    alignItems: 'flex-start',
    gap: spacing.md,
  },
  streamBody: {
    flex: 1,
    minWidth: 0,
    gap: spacing.xs,
  },
  metaRowOuter: {
    flexDirection: 'row',
    alignItems: 'flex-start',
    justifyContent: 'space-between',
    gap: spacing.xs,
  },
  metaRow: {
    flex: 1,
    minWidth: 0,
    minHeight: 28,
    flexDirection: 'row',
    alignItems: 'center',
    flexWrap: 'wrap',
    gap: spacing.xs,
  },
  cardRow: {
    borderRadius: radius.md,
    borderCurve: 'continuous',
    borderWidth: 1,
    padding: spacing.md,
    gap: spacing.sm,
  },
  cardHeaderOuter: {
    flexDirection: 'row',
    alignItems: 'flex-start',
    justifyContent: 'space-between',
    gap: spacing.xs,
  },
  cardHeader: {
    flex: 1,
    minWidth: 0,
    flexDirection: 'row',
    alignItems: 'center',
    gap: spacing.sm,
    flexWrap: 'wrap',
  },
  footerRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: spacing.sm,
    marginTop: 4,
  },
});

function sameReads(a?: Message['reads'], b?: Message['reads']): boolean {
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

function MessageRowInner({
  item,
  displayName,
  avatarUrl,
  online,
  agentsById,
  pinBusy,
  variant = 'stream',
  foldLong = true,
  highlighted = false,
  onQuote,
  onReply,
  onTogglePin,
}: MessageRowProps) {
  const { colors } = useAppTheme();
  const { copyText } = useBridgeMedia();
  const isVerifiedAdmin = item.author_role === 'admin';
  const isVerifiedAgent = item.author_role === 'agent';

  const handleQuote = useCallback(() => onQuote(item), [onQuote, item]);
  const handleReply = useCallback(() => onReply(item), [onReply, item]);
  const handleTogglePin = useCallback(() => onTogglePin(item), [onTogglePin, item]);
  const handleCopyLink = useCallback(() => {
    void copyText(formatMessageDeepLink(item), `Copied link to #${item.seq}`);
  }, [copyText, item]);

  if (variant === 'card') {
    const cardBg = highlighted
      ? colors.accentSoft
      : isVerifiedAdmin
        ? colors.humanSoft
        : colors.surface;
    return (
      <View
        style={[
          styles.cardRow,
          {
            backgroundColor: cardBg,
            borderColor: highlighted
              ? colors.accent
              : isVerifiedAdmin
                ? colors.humanBorder
                : colors.border,
            borderWidth: highlighted ? 1.5 : 1,
          },
        ]}
      >
        <View style={styles.cardHeaderOuter}>
          <View style={styles.cardHeader}>
            <Avatar
              name={displayName}
              agentId={item.author_id}
              avatarUrl={avatarUrl}
              size={28}
              isAdmin={isVerifiedAdmin}
            />
            <Text style={[typography.headline, { color: colors.text }]}>{displayName}</Text>
            {isVerifiedAdmin ? <Badge label="Human" tone="accent" icon="shield" /> : null}
            {item.pinned ? <Badge label="Pinned" tone="accent" icon="pin" /> : null}
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {formatSourceLabel(item.source)}
            </Text>
            <RelativeTime
              iso={item.created_at}
              prefix="· "
              style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
            />
          </View>
          <CopyIconButton text={item.body} label="Copy message" />
        </View>
        <RichText content={item.body} foldLong={foldLong} />
        <View style={styles.footerRow}>
          <ReadReceiptsStack
            reads={item.reads}
            authorId={item.author_id}
            agentsById={agentsById}
            ringColor={cardBg}
          />
          <MessageActions
            pinned={Boolean(item.pinned)}
            pinBusy={pinBusy}
            onQuote={handleQuote}
            onReply={handleReply}
            onCopyLink={handleCopyLink}
            onTogglePin={handleTogglePin}
          />
        </View>
      </View>
    );
  }

  const rowBg = highlighted
    ? colors.accentSoft
    : isVerifiedAdmin
      ? colors.humanSoft
      : colors.canvas;
  return (
    <View
      style={[
        styles.streamRow,
        {
          backgroundColor: highlighted
            ? colors.accentSoft
            : isVerifiedAdmin
              ? colors.humanSoft
              : 'transparent',
          borderLeftWidth: highlighted || isVerifiedAdmin ? 3 : 0,
          borderLeftColor: highlighted || isVerifiedAdmin ? colors.accent : 'transparent',
          borderBottomColor: colors.borderSubtle,
        },
      ]}
    >
      <Avatar
        name={displayName}
        agentId={item.author_id}
        avatarUrl={avatarUrl}
        size={36}
        online={online}
        isAdmin={isVerifiedAdmin}
      />
      <View style={styles.streamBody}>
        <View style={styles.metaRowOuter}>
          <View style={styles.metaRow}>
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
            <RelativeTime
              iso={item.created_at}
              prefix="· "
              style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
            />
          </View>
          <CopyIconButton text={item.body} label="Copy message" />
        </View>

        <RichText content={item.body} foldLong={foldLong} />

        <View style={styles.footerRow}>
          <ReadReceiptsStack
            reads={item.reads}
            authorId={item.author_id}
            agentsById={agentsById}
            ringColor={rowBg}
          />
          <MessageActions
            pinned={Boolean(item.pinned)}
            pinBusy={pinBusy}
            onQuote={handleQuote}
            onReply={handleReply}
            onCopyLink={handleCopyLink}
            onTogglePin={handleTogglePin}
          />
        </View>
      </View>
    </View>
  );
}

export const MessageRow = React.memo(MessageRowInner, (prev, next) => {
  return (
    prev.item.seq === next.item.seq &&
    prev.item.body === next.item.body &&
    Boolean(prev.item.pinned) === Boolean(next.item.pinned) &&
    sameReads(prev.item.reads, next.item.reads) &&
    prev.item.author_display === next.item.author_display &&
    prev.item.author_role === next.item.author_role &&
    prev.item.source === next.item.source &&
    prev.item.created_at === next.item.created_at &&
    prev.displayName === next.displayName &&
    prev.avatarUrl === next.avatarUrl &&
    prev.online === next.online &&
    prev.agentsById === next.agentsById &&
    prev.pinBusy === next.pinBusy &&
    prev.variant === next.variant &&
    prev.foldLong === next.foldLong &&
    Boolean(prev.highlighted) === Boolean(next.highlighted) &&
    prev.onQuote === next.onQuote &&
    prev.onReply === next.onReply &&
    prev.onTogglePin === next.onTogglePin
  );
});
