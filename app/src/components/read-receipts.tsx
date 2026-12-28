import * as Haptics from 'expo-haptics';
import React, { useMemo, useState } from 'react';
import { Modal, Platform, Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { formatExactTimestamp } from '@/lib/format';
import { useOptionalBridgeMedia } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, MessageRead, ProjectMemberProfile } from '@/types/bridge';

export interface ReadReceiptsStackProps {
  reads?: MessageRead[];
  authorId: string;
  agentsById: Map<string, AgentPresence>;
  ringColor?: string;
}

const MAX_VISIBLE_AVATARS = 4;

const styles = StyleSheet.create({
  trigger: {
    flexDirection: 'row',
    alignItems: 'center',
    minHeight: 28,
    paddingHorizontal: 6,
    paddingVertical: 3,
    borderRadius: radius.full,
    gap: 6,
  },
  avatarStack: {
    flexDirection: 'row',
    alignItems: 'center',
  },
  avatarRing: {
    borderWidth: 2,
    borderRadius: 999,
  },
  overflowBadge: {
    minWidth: 22,
    height: 22,
    borderRadius: 11,
    paddingHorizontal: 5,
    alignItems: 'center',
    justifyContent: 'center',
    marginLeft: -4,
    borderWidth: 2,
  },
  modalBackdrop: {
    flex: 1,
    backgroundColor: 'rgba(6, 10, 18, 0.72)',
    justifyContent: 'center',
    alignItems: 'center',
    padding: spacing.lg,
  },
  sheet: {
    width: '100%',
    maxWidth: 400,
    maxHeight: '72%',
    borderRadius: radius.lg,
    borderCurve: 'continuous',
    borderWidth: 1,
    overflow: 'hidden',
  },
  sheetHeader: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingHorizontal: spacing.lg,
    paddingVertical: spacing.md,
    borderBottomWidth: 1,
  },
  readerRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: spacing.md,
    paddingHorizontal: spacing.lg,
    paddingVertical: spacing.md,
    borderBottomWidth: 1,
  },
  readerIdentity: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: spacing.sm,
    flex: 1,
    minWidth: 0,
  },
  readerTimes: {
    alignItems: 'flex-end',
    flexShrink: 0,
    gap: 2,
  },
});

function formatReaderDisplayName(
  readerId: string,
  agent?: AgentPresence,
  humanMember?: ProjectMemberProfile,
  callerDisplayName?: string | null,
): string {
  if (agent?.display_name) return agent.display_name;
  if (humanMember?.display_name) return humanMember.display_name;
  if (callerDisplayName) return callerDisplayName;
  const trimmed = readerId.trim();
  if (!trimmed) return 'Unknown';
  if (/^[a-z0-9]+$/.test(trimmed)) {
    return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
  }
  return trimmed;
}

export const ReadReceiptsStack = React.memo(function ReadReceiptsStack({
  reads,
  authorId,
  agentsById,
  ringColor,
}: ReadReceiptsStackProps) {
  const { colors } = useAppTheme();
  const media = useOptionalBridgeMedia();
  const [open, setOpen] = useState(false);

  const visibleReads = useMemo(() => {
    if (!reads || reads.length === 0) return [];
    const authorLower = authorId.toLowerCase();
    return reads
      .filter((r) => r.reader_id.toLowerCase() !== authorLower)
      .slice()
      .sort((a, b) => a.read_at.localeCompare(b.read_at));
  }, [authorId, reads]);

  if (visibleReads.length === 0) {
    return <View />;
  }

  const resolveReader = (readerId: string) => {
    const lower = readerId.toLowerCase();
    const agent = agentsById.get(lower);
    const human = media?.humanMembersById.get(lower);
    const isCaller = media?.caller?.agent_id?.toLowerCase() === lower;
    const displayName = formatReaderDisplayName(
      readerId,
      agent,
      human,
      isCaller ? media?.caller?.display_name : null,
    );
    const avatarUrl =
      agent?.avatar_url || human?.avatar_url || (isCaller ? media?.caller?.avatar_url : null);
    return { agent, displayName, avatarUrl };
  };

  const stacked = visibleReads.slice(0, MAX_VISIBLE_AVATARS);
  const overflowCount = Math.max(0, visibleReads.length - stacked.length);
  const borderBg = ringColor ?? colors.canvas;

  const accessibilityNames = visibleReads
    .map((r) => resolveReader(r.reader_id).displayName)
    .join(', ');

  return (
    <>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`Seen by ${accessibilityNames}. Tap for read timestamps.`}
        hitSlop={6}
        onPress={() => {
          if (Platform.OS === 'ios') {
            void Haptics.selectionAsync();
          }
          setOpen(true);
        }}
        style={({ pressed }) => [
          styles.trigger,
          {
            backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
            opacity: pressed ? 0.8 : 1,
          },
        ]}
      >
        <View style={styles.avatarStack}>
          {stacked.map((entry, idx) => {
            const { agent, displayName, avatarUrl } = resolveReader(entry.reader_id);
            return (
              <View
                key={`${entry.reader_id}-${idx}`}
                style={[
                  styles.avatarRing,
                  {
                    borderColor: borderBg,
                    marginLeft: idx === 0 ? 0 : -5,
                    zIndex: stacked.length - idx,
                  },
                ]}
              >
                <Avatar
                  name={displayName}
                  agentId={entry.reader_id}
                  avatarUrl={avatarUrl}
                  size={21}
                  isAdmin={!agent}
                />
              </View>
            );
          })}
          {overflowCount > 0 ? (
            <View
              style={[
                styles.overflowBadge,
                {
                  backgroundColor: colors.surfaceRaised,
                  borderColor: borderBg,
                },
              ]}
            >
              <Text
                style={[
                  typography.caption,
                  typography.tabular,
                  { color: colors.textSecondary, fontSize: 10, fontWeight: '700' },
                ]}
              >
                {`+${overflowCount}`}
              </Text>
            </View>
          ) : null}
        </View>
      </Pressable>

      {/* Read receipt details sheet — mounted strictly on demand so list cells never allocate hidden Modals */}
      {open ? (
        <Modal
          visible
          transparent
          animationType="fade"
          onRequestClose={() => setOpen(false)}
        >
          <Pressable style={styles.modalBackdrop} onPress={() => setOpen(false)}>
            <Pressable
              onPress={(e) => e.stopPropagation()}
              style={[
                styles.sheet,
                {
                  backgroundColor: colors.surface,
                  borderColor: colors.border,
                  boxShadow: colors.shadowCard,
                },
              ]}
            >
              <View style={[styles.sheetHeader, { borderBottomColor: colors.border }]}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                  <Icon name="check-circle" size={16} color={colors.accent} />
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {`Seen by ${visibleReads.length}`}
                  </Text>
                </View>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Close read receipts"
                  hitSlop={8}
                  onPress={() => setOpen(false)}
                  style={({ pressed }) => ({
                    width: 28,
                    height: 28,
                    borderRadius: 14,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.surfaceMuted,
                    alignItems: 'center',
                    justifyContent: 'center',
                  })}
                >
                  <Icon name="close" size={14} color={colors.textSecondary} />
                </Pressable>
              </View>

              <ScrollView>
                {visibleReads.map((entry, idx) => {
                  const { agent, displayName, avatarUrl } = resolveReader(entry.reader_id);
                  return (
                    <View
                      key={entry.reader_id}
                      style={[
                        styles.readerRow,
                        {
                          borderBottomWidth: idx < visibleReads.length - 1 ? 1 : 0,
                          borderBottomColor: colors.borderSubtle,
                        },
                      ]}
                    >
                      <View style={styles.readerIdentity}>
                        <Avatar
                          name={displayName}
                          agentId={entry.reader_id}
                          avatarUrl={avatarUrl}
                          size={34}
                          online={agent?.online}
                          isAdmin={!agent}
                        />
                        <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                          <Text
                            numberOfLines={1}
                            style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}
                          >
                            {displayName}
                          </Text>
                          <Text
                            numberOfLines={1}
                            style={[typography.caption, typography.mono, { color: colors.textMuted }]}
                          >
                            {`@${entry.reader_id}`}
                          </Text>
                        </View>
                      </View>

                      <View style={styles.readerTimes}>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.text, fontWeight: '600' },
                          ]}
                        >
                          {formatExactTimestamp(entry.read_at)}
                        </Text>
                        <RelativeTime
                          iso={entry.read_at}
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.textMuted },
                          ]}
                        />
                      </View>
                    </View>
                  );
                })}
              </ScrollView>
            </Pressable>
          </Pressable>
        </Modal>
      ) : null}
    </>
  );
});
