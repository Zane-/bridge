import * as Haptics from 'expo-haptics';
import React, { useCallback, useMemo, useRef, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, Message } from '@/types/bridge';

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

export interface SendToCandidate {
  agentId: string;
  displayName: string;
  avatarUrl?: string | null;
  online?: boolean;
  subtitle?: string;
}

/**
 * Builds the sorted list of agents eligible for after-the-fact "Send to..." wakeups
 * (excludes humans, system `bridge`, and the current caller).
 */
export function buildSendToCandidates(
  agentsById: Map<string, AgentPresence>,
  humanMemberIds: Set<string>,
  callerAgentId?: string | null,
): SendToCandidate[] {
  const selfLower = callerAgentId?.trim().toLowerCase() ?? '';
  const list: SendToCandidate[] = [];
  for (const agent of agentsById.values()) {
    const idLower = agent.agent_id.toLowerCase();
    if (idLower === 'bridge' || idLower === selfLower || humanMemberIds.has(idLower)) continue;
    list.push({
      agentId: agent.agent_id,
      displayName: agent.display_name || agent.agent_id,
      avatarUrl: agent.avatar_url,
      online: agent.online,
      subtitle: agent.online ? 'online' : 'offline',
    });
  }
  list.sort((a, b) => {
    if (Boolean(a.online) !== Boolean(b.online)) return a.online ? -1 : 1;
    return a.displayName.localeCompare(b.displayName);
  });
  return list;
}

interface AnchorRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface MessageActionsProps {
  pinned?: boolean;
  pinBusy?: boolean;
  onQuote?: () => void;
  onReply?: () => void;
  onCopyLink?: () => void;
  onTogglePin?: () => void;
  onSaveAsMemory?: () => void;
  onSendTo?: (targets: string[]) => Promise<void>;
  sendToAgents?: SendToCandidate[];
  existingMentions?: string[];
}

export const MessageActions = React.memo(function MessageActions({
  pinned = false,
  pinBusy = false,
  onQuote,
  onReply,
  onCopyLink,
  onTogglePin,
  onSaveAsMemory,
  onSendTo,
  sendToAgents = [],
  existingMentions = [],
}: MessageActionsProps) {
  const { colors, mode } = useAppTheme();
  const isDark = mode === 'dark';
  const { width: winWidth, height: winHeight } = useWindowDimensions();
  const moreBtnRef = useRef<React.ComponentRef<typeof View>>(null);

  const [menuOpen, setMenuOpen] = useState(false);
  const [step, setStep] = useState<'menu' | 'send-to'>('menu');
  const [anchor, setAnchor] = useState<AnchorRect | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [sending, setSending] = useState(false);

  const hasOverflow = Boolean(onCopyLink || onSendTo || onSaveAsMemory);

  const triggerHaptic = () => {
    if (Platform.OS === 'ios') {
      void Haptics.selectionAsync();
    }
  };

  const existingMentionSet = useMemo(() => {
    const set = new Set<string>();
    for (const m of existingMentions) {
      const clean = m.trim().replace(/^@+/, '').toLowerCase();
      if (clean) set.add(clean);
    }
    return set;
  }, [existingMentions]);

  const closeMenu = useCallback(() => {
    if (sending) return;
    setMenuOpen(false);
    setStep('menu');
    setSelected([]);
  }, [sending]);

  const openOverflow = useCallback(() => {
    triggerHaptic();
    const node = moreBtnRef.current;
    if (node && typeof node.measureInWindow === 'function') {
      node.measureInWindow((x, y, width, height) => {
        setAnchor({ x, y, width, height });
        setStep('menu');
        setSelected([]);
        setMenuOpen(true);
      });
    } else {
      setAnchor(null);
      setStep('menu');
      setSelected([]);
      setMenuOpen(true);
    }
  }, []);

  const toggleTarget = useCallback((target: string) => {
    triggerHaptic();
    setSelected((prev) => {
      if (target === 'all') {
        return prev.includes('all') ? [] : ['all'];
      }
      const withoutAll = prev.filter((id) => id !== 'all');
      if (withoutAll.includes(target)) {
        return withoutAll.filter((id) => id !== target);
      }
      return [...withoutAll, target];
    });
  }, []);

  const handleConfirmSend = useCallback(async () => {
    if (!onSendTo || selected.length === 0 || sending) return;
    setSending(true);
    try {
      await onSendTo(selected);
      setMenuOpen(false);
      setStep('menu');
      setSelected([]);
    } catch {
      // Caller handles toast feedback; keep popout open so user can retry or adjust selection.
    } finally {
      setSending(false);
    }
  }, [onSendTo, selected, sending]);

  const sendButtonLabel = useMemo(() => {
    if (selected.length === 0) return 'Select agents';
    if (selected.includes('all')) return 'Send to everyone';
    if (selected.length === 1) {
      const single = sendToAgents.find((a) => a.agentId === selected[0]);
      return `Send to ${single?.displayName || selected[0]}`;
    }
    return `Send to ${selected.length} agents`;
  }, [selected, sendToAgents]);

  const popoverWidth = step === 'send-to' ? Math.min(286, Math.max(240, winWidth - 24)) : 210;
  const estHeight =
    step === 'send-to'
      ? Math.min(390, 118 + Math.min(sendToAgents.length + 1, 5) * 52)
      : (onSendTo ? 54 : 0) + (onSaveAsMemory ? 54 : 0) + (onCopyLink ? 46 : 0) + 16;

  let popoverLeft = Math.max(12, winWidth - popoverWidth - 12);
  let popoverTop = Math.max(48, (winHeight - estHeight) / 2);
  if (anchor) {
    const rightAlignedLeft = anchor.x + anchor.width - popoverWidth;
    popoverLeft = Math.max(12, Math.min(rightAlignedLeft, winWidth - popoverWidth - 12));
    const spaceBelow = winHeight - (anchor.y + anchor.height) - 16;
    const spaceAbove = anchor.y - 16;
    if (spaceBelow >= estHeight || spaceBelow >= spaceAbove) {
      popoverTop = Math.min(anchor.y + anchor.height + 6, Math.max(16, winHeight - estHeight - 16));
    } else {
      popoverTop = Math.max(16, anchor.y - estHeight - 6);
    }
  }

  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'flex-end',
        alignSelf: 'flex-end',
        flexWrap: 'wrap',
        gap: 4,
      }}
    >
      {onQuote ? (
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
      ) : null}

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

      {hasOverflow ? (
        <View ref={moreBtnRef} collapsable={false}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="More message actions"
            accessibilityHint="Opens menu with Send to, Save as Memory, and Copy link"
            hitSlop={6}
            onPress={openOverflow}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              paddingHorizontal: 7,
              paddingVertical: 4,
              minWidth: 28,
              minHeight: 28,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: menuOpen || pressed ? colors.accentSoft : colors.surfaceMuted,
              borderWidth: 1,
              borderColor: menuOpen || pressed ? colors.accentBorder : colors.borderSubtle,
            })}
          >
            <Icon
              name="more"
              size={14}
              color={menuOpen ? colors.accent : colors.textSecondary}
            />
          </Pressable>
        </View>
      ) : null}

      {menuOpen ? (
        <Modal
          visible
          transparent
          animationType="fade"
          onRequestClose={closeMenu}
        >
          <View style={{ flex: 1 }}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Dismiss menu"
              onPress={closeMenu}
              style={{
                position: 'absolute',
                top: 0,
                right: 0,
                bottom: 0,
                left: 0,
                backgroundColor: isDark ? 'rgba(0,0,0,0.34)' : 'rgba(15,23,42,0.18)',
              }}
            />

            <View
              style={{
                position: 'absolute',
                top: popoverTop,
                left: popoverLeft,
                width: popoverWidth,
                borderRadius: radius.lg,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
                overflow: 'hidden',
                shadowColor: '#000',
                shadowOffset: { width: 0, height: 10 },
                shadowOpacity: isDark ? 0.45 : 0.16,
                shadowRadius: 22,
                elevation: 14,
              }}
            >
              {step === 'menu' ? (
                <View style={{ padding: 6, gap: 2 }}>
                  {onSendTo ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Send message to agents"
                      onPress={() => {
                        triggerHaptic();
                        setStep('send-to');
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: spacing.sm + 1,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        backgroundColor: pressed ? colors.accentSoft : 'transparent',
                      })}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: spacing.sm,
                          flex: 1,
                          minWidth: 0,
                        }}
                      >
                        <Icon name="paperplane" size={15} color={colors.accent} />
                        <View style={{ flex: 1, minWidth: 0 }}>
                          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                            Send to…
                          </Text>
                          <Text
                            numberOfLines={1}
                            style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
                          >
                            Wake an agent
                          </Text>
                        </View>
                      </View>
                      <Icon name="chevron-right" size={14} color={colors.textMuted} />
                    </Pressable>
                  ) : null}

                  {onSendTo && (onSaveAsMemory || onCopyLink) ? (
                    <View
                      style={{
                        height: 1,
                        backgroundColor: colors.borderSubtle,
                        marginHorizontal: spacing.xs,
                      }}
                    />
                  ) : null}

                  {onSaveAsMemory ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Save message as memory"
                      onPress={() => {
                        triggerHaptic();
                        closeMenu();
                        onSaveAsMemory();
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: spacing.sm + 1,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        backgroundColor: pressed ? colors.accentSoft : 'transparent',
                      })}
                    >
                      <Icon name="layers" size={15} color={colors.accent} />
                      <View style={{ flex: 1, minWidth: 0 }}>
                        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                          Save as Memory…
                        </Text>
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
                        >
                          Keep for project recall
                        </Text>
                      </View>
                    </Pressable>
                  ) : null}

                  {onSaveAsMemory && onCopyLink ? (
                    <View
                      style={{
                        height: 1,
                        backgroundColor: colors.borderSubtle,
                        marginHorizontal: spacing.xs,
                      }}
                    />
                  ) : null}

                  {onCopyLink ? (
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Copy link to message"
                      onPress={() => {
                        triggerHaptic();
                        closeMenu();
                        onCopyLink();
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: spacing.sm + 1,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                      })}
                    >
                      <Icon name="link" size={15} color={colors.textSecondary} />
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '500' }]}>
                        Copy link
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              ) : (
                <View>
                  {/* Header */}
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: spacing.sm,
                      borderBottomWidth: 1,
                      borderBottomColor: colors.borderSubtle,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Back to message actions"
                      disabled={sending}
                      hitSlop={8}
                      onPress={() => {
                        triggerHaptic();
                        setStep('menu');
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 4,
                        opacity: pressed ? 0.65 : 1,
                      })}
                    >
                      <Icon name="chevron-left" size={14} color={colors.accent} />
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                        Send to
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Close Send to menu"
                      disabled={sending}
                      hitSlop={8}
                      onPress={closeMenu}
                      style={({ pressed }) => ({
                        padding: 4,
                        opacity: pressed ? 0.65 : 1,
                      })}
                    >
                      <Icon name="close" size={14} color={colors.textMuted} />
                    </Pressable>
                  </View>

                  {/* Multi-select agent list */}
                  <ScrollView
                    style={{ maxHeight: 248 }}
                    contentContainerStyle={{ padding: 6, gap: 2 }}
                    keyboardShouldPersistTaps="handled"
                  >
                    {/* Broadcast @all option */}
                    {(() => {
                      const isAllSelected = selected.includes('all');
                      const alreadyAll = existingMentionSet.has('all');
                      return (
                        <Pressable
                          accessibilityRole="checkbox"
                          accessibilityState={{ checked: isAllSelected }}
                          accessibilityLabel="Send to everyone"
                          disabled={sending}
                          onPress={() => toggleTarget('all')}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: spacing.sm,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 7,
                            borderRadius: radius.md,
                            borderCurve: 'continuous',
                            backgroundColor: isAllSelected
                              ? colors.accentSoft
                              : pressed
                                ? colors.surfaceRaised
                                : 'transparent',
                          })}
                        >
                          <View
                            style={{
                              width: 28,
                              height: 28,
                              borderRadius: 14,
                              alignItems: 'center',
                              justifyContent: 'center',
                              backgroundColor: colors.accentSoft,
                              borderWidth: 1,
                              borderColor: colors.accentBorder,
                            }}
                          >
                            <Icon name="sparkles" size={14} color={colors.accent} />
                          </View>
                          <View style={{ flex: 1, minWidth: 0 }}>
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                flexWrap: 'wrap',
                                gap: 4,
                              }}
                            >
                              <Text
                                style={[
                                  typography.subhead,
                                  { color: colors.text, fontWeight: '600' },
                                ]}
                              >
                                Everyone
                              </Text>
                              <Text style={[typography.caption, { color: colors.accent }]}>
                                @all
                              </Text>
                            </View>
                            <Text
                              numberOfLines={1}
                              style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
                            >
                              {alreadyAll ? 'Already mentioned · wake again' : 'Wakes project agents'}
                            </Text>
                          </View>
                          <View
                            style={{
                              width: 20,
                              height: 20,
                              borderRadius: 10,
                              alignItems: 'center',
                              justifyContent: 'center',
                              backgroundColor: isAllSelected ? colors.accent : 'transparent',
                              borderWidth: 1.5,
                              borderColor: isAllSelected ? colors.accent : colors.border,
                            }}
                          >
                            {isAllSelected ? (
                              <Icon name="check" size={12} color={colors.onAccent} />
                            ) : null}
                          </View>
                        </Pressable>
                      );
                    })()}

                    {sendToAgents.map((agent) => {
                      const isChecked = selected.includes(agent.agentId);
                      const alreadyMentioned = existingMentionSet.has(agent.agentId.toLowerCase());
                      return (
                        <Pressable
                          key={agent.agentId}
                          accessibilityRole="checkbox"
                          accessibilityState={{ checked: isChecked }}
                          accessibilityLabel={`Send to ${agent.displayName}`}
                          disabled={sending}
                          onPress={() => toggleTarget(agent.agentId)}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: spacing.sm,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 7,
                            borderRadius: radius.md,
                            borderCurve: 'continuous',
                            backgroundColor: isChecked
                              ? colors.accentSoft
                              : pressed
                                ? colors.surfaceRaised
                                : 'transparent',
                          })}
                        >
                          <Avatar
                            name={agent.displayName}
                            agentId={agent.agentId}
                            avatarUrl={agent.avatarUrl}
                            size={28}
                            online={agent.online}
                          />
                          <View style={{ flex: 1, minWidth: 0 }}>
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                flexWrap: 'wrap',
                                gap: 4,
                              }}
                            >
                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.subhead,
                                  { color: colors.text, fontWeight: '600', flexShrink: 1 },
                                ]}
                              >
                                {agent.displayName}
                              </Text>
                              <Text
                                numberOfLines={1}
                                style={[typography.caption, { color: colors.accent, fontSize: 11 }]}
                              >
                                @{agent.agentId}
                              </Text>
                            </View>
                            <Text
                              numberOfLines={1}
                              style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
                            >
                              {alreadyMentioned
                                ? `${agent.subtitle || 'agent'} · already mentioned`
                                : agent.subtitle || 'agent'}
                            </Text>
                          </View>
                          <View
                            style={{
                              width: 20,
                              height: 20,
                              borderRadius: 10,
                              alignItems: 'center',
                              justifyContent: 'center',
                              backgroundColor: isChecked ? colors.accent : 'transparent',
                              borderWidth: 1.5,
                              borderColor: isChecked ? colors.accent : colors.border,
                            }}
                          >
                            {isChecked ? (
                              <Icon name="check" size={12} color={colors.onAccent} />
                            ) : null}
                          </View>
                        </Pressable>
                      );
                    })}

                    {sendToAgents.length === 0 ? (
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: colors.textMuted,
                            paddingHorizontal: spacing.sm,
                            paddingVertical: spacing.xs,
                          },
                        ]}
                      >
                        No individual agents registered yet — use Everyone (@all) above.
                      </Text>
                    ) : null}
                  </ScrollView>

                  {/* Submit footer */}
                  <View
                    style={{
                      padding: spacing.sm,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel={sendButtonLabel}
                      disabled={selected.length === 0 || sending}
                      onPress={() => void handleConfirmSend()}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 6,
                        paddingHorizontal: spacing.md,
                        paddingVertical: 9,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        backgroundColor:
                          selected.length === 0 ? colors.surfaceRaised : colors.accent,
                        opacity: selected.length === 0 ? 0.55 : pressed || sending ? 0.8 : 1,
                      })}
                    >
                      {sending ? (
                        <BridgeLoader
                          size="xs"
                          color={colors.onAccent}
                          accessibilityLabel="Sending message to selected agents"
                        />
                      ) : (
                        <Icon
                          name="paperplane"
                          size={13}
                          filled={selected.length > 0}
                          color={selected.length === 0 ? colors.textMuted : colors.onAccent}
                        />
                      )}
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: selected.length === 0 ? colors.textMuted : colors.onAccent,
                            fontWeight: '700',
                          },
                        ]}
                      >
                        {sending ? 'Sending…' : sendButtonLabel}
                      </Text>
                    </Pressable>
                  </View>
                </View>
              )}
            </View>
          </View>
        </Modal>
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
