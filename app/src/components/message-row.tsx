import React, { useCallback, useMemo, useState } from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';

import { ApprovalCard } from '@/components/approval-card';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { CopyIconButton } from '@/components/copy-button';
import { FlowFixProposalCard } from '@/components/flows/flow-fix-proposal-card';
import { Icon } from '@/components/icon';
import { buildSendToCandidates, MessageActions } from '@/components/message-actions';
import { NotStartedNotes } from '@/components/not-started-notes';
import { ReadReceiptsStack } from '@/components/read-receipts';
import { RelativeTime } from '@/components/relative-time';
import { RichText } from '@/components/rich-text';
import { SelectTextIconButton } from '@/components/select-text-modal';
import { formatMessageDeepLink } from '@/lib/bridge-links';
import { hasFlowFixProposalMarker, parseFlowFixProposals } from '@/lib/flow-proposals';
import { formatSourceLabel, getAfterTheFactMentions } from '@/lib/format';
import type { InlineApprovalMode } from '@/lib/inline-approvals';
import { sameNotStarted } from '@/lib/not-started';
import { useBridgeMedia } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, ApprovalRequest, Message } from '@/types/bridge';
import type { FlowFixProposalActionResult } from '@/types/flows';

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
  inlineApproval?: ApprovalRequest | null;
  inlineApprovalMode?: InlineApprovalMode | null;
  onJumpToApprovalSeq?: (seq: number) => void;
  onDryRunFlowProposal?: (proposalId: string) => Promise<FlowFixProposalActionResult>;
  onApplyFlowProposal?: (proposalId: string) => Promise<FlowFixProposalActionResult>;
  onInspectFlowRun?: (runId: string, flowId?: string) => void;
  onQuote: (msg: Message) => void;
  onReply?: (msg: Message) => void;
  onTogglePin: (msg: Message) => void;
  onSaveAsMemory?: (msg: Message) => void;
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

function sameMentions(a?: string[], b?: string[]): boolean {
  const la = a ?? [];
  const lb = b ?? [];
  if (la.length !== lb.length) return false;
  for (let i = 0; i < la.length; i += 1) {
    if (la[i] !== lb[i]) return false;
  }
  return true;
}

function resolveAuditBadge(approval: ApprovalRequest): {
  label: string;
  tone: BadgeTone;
  icon?: 'check' | 'alert';
} {
  switch (approval.state) {
    case 'approved':
      return { label: approval.decision || 'Approved', tone: 'success', icon: 'check' };
    case 'rejected':
      return { label: approval.decision || 'Rejected', tone: 'danger', icon: 'alert' };
    case 'decided':
      return {
        label: approval.kind === 'decision' ? 'Decision Made' : approval.decision || 'Decided',
        tone: 'accent',
        icon: 'check',
      };
    case 'cancelled':
      return { label: 'Cancelled', tone: 'muted' };
    case 'expired':
      return { label: 'Expired', tone: 'muted' };
    case 'pending':
    default:
      return { label: 'Pending', tone: 'warning', icon: 'alert' };
  }
}

export function InlineApprovalAuditChip({
  approval,
  rawBody,
  foldLong,
  onJumpToApprovalSeq,
}: {
  approval: ApprovalRequest;
  rawBody: string;
  foldLong: boolean;
  onJumpToApprovalSeq?: (seq: number) => void;
}) {
  const { colors } = useAppTheme();
  const [showRaw, setShowRaw] = useState(false);
  const badge = resolveAuditBadge(approval);
  const picks =
    approval.selected_options && approval.selected_options.length > 0
      ? approval.selected_options.join(', ')
      : approval.decision || approval.state;
  const canJump = approval.message_seq != null && Boolean(onJumpToApprovalSeq);

  return (
    <View style={{ gap: spacing.xs }}>
      <View
        style={{
          backgroundColor: colors.surfaceRaised,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.border,
          paddingHorizontal: spacing.md,
          paddingVertical: spacing.sm,
          gap: 6,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: spacing.xs,
              flex: 1,
              minWidth: 0,
            }}
          >
            <Badge label={badge.label} tone={badge.tone} icon={badge.icon} />
            <Text
              numberOfLines={2}
              style={[typography.subhead, { color: colors.text, fontWeight: '600', flexShrink: 1 }]}
            >
              {approval.title}
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            {canJump ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Jump to decision card"
                onPress={() => onJumpToApprovalSeq?.(approval.message_seq!)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 3,
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 4,
                  borderRadius: radius.full,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  View card
                </Text>
                <Icon name="chevron-right" size={12} color={colors.accent} />
              </Pressable>
            ) : null}
            <Pressable
              accessibilityRole="button"
              onPress={() => setShowRaw((prev) => !prev)}
              style={({ pressed }) => ({
                paddingHorizontal: 6,
                paddingVertical: 4,
                opacity: pressed ? 0.7 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                {showRaw ? 'Hide' : 'Log'}
              </Text>
            </Pressable>
          </View>
        </View>

        <Text style={[typography.caption, { color: colors.textSecondary }]}>
          {`${approval.kind === 'decision' ? 'Picks' : 'Outcome'}: ${picks}${approval.decided_by ? ` · by ${approval.decided_by}` : ''}`}
        </Text>
        {approval.decision_text ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {`Other: ${approval.decision_text}`}
          </Text>
        ) : null}
        {approval.decision_note ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {`Note: ${approval.decision_note}`}
          </Text>
        ) : null}
      </View>

      {showRaw ? <RichText content={rawBody} foldLong={foldLong} /> : null}
    </View>
  );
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
  inlineApproval,
  inlineApprovalMode,
  onJumpToApprovalSeq,
  onDryRunFlowProposal,
  onApplyFlowProposal,
  onInspectFlowRun,
  onQuote,
  onReply,
  onTogglePin,
  onSaveAsMemory,
}: MessageRowProps) {
  const { colors } = useAppTheme();
  const { caller, copyText, humanMembersById, sendMessageTo, showToast } = useBridgeMedia();
  const authorLower = item.author_id.toLowerCase();
  const humanMember = humanMembersById.get(authorLower);
  const isVerifiedHuman =
    item.author_role === 'admin' ||
    Boolean(humanMember) ||
    (item.source === 'web' && !agentsById.has(authorLower));
  const isVerifiedAgent = !isVerifiedHuman && item.author_role === 'agent';
  const isOwnMessage = Boolean(
    caller?.agent_id && authorLower === caller.agent_id.toLowerCase(),
  );
  const canWrite = caller?.role !== 'read_only';
  const resolvedDisplayName =
    humanMember?.display_name ||
    (isOwnMessage && caller?.display_name ? caller.display_name : displayName);
  const resolvedAvatarUrl =
    avatarUrl ||
    humanMember?.avatar_url ||
    (isOwnMessage ? caller?.avatar_url : null) ||
    null;

  const sendToAgents = useMemo(() => {
    const humanIds = new Set<string>(humanMembersById.keys());
    return buildSendToCandidates(agentsById, humanIds, caller?.agent_id);
  }, [agentsById, caller?.agent_id, humanMembersById]);

  const afterTheFactMentions = useMemo(
    () => getAfterTheFactMentions(item.body, item.mentions, agentsById),
    [agentsById, item.body, item.mentions],
  );

  const parsedFlowProposals = useMemo(() => {
    if (!hasFlowFixProposalMarker(item.body)) return null;
    const parsed = parseFlowFixProposals(item.body);
    return parsed.proposals.length > 0 ? parsed : null;
  }, [item.body]);

  const copyableBody = parsedFlowProposals?.cleanedBody || item.body;

  const handleQuote = useCallback(() => onQuote(item), [onQuote, item]);
  const handleReply = useCallback(() => onReply?.(item), [onReply, item]);
  const handleTogglePin = useCallback(() => onTogglePin(item), [onTogglePin, item]);
  const handleSaveAsMemory = useCallback(() => onSaveAsMemory?.(item), [onSaveAsMemory, item]);
  const handleCopyLink = useCallback(() => {
    void copyText(formatMessageDeepLink(item), `Copied link to #${item.seq}`);
  }, [copyText, item]);
  const handleSendTo = useCallback(
    async (targets: string[]) => {
      try {
        await sendMessageTo(item.seq, targets);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to send message to agents', 'danger');
        throw err;
      }
    },
    [item.seq, sendMessageTo, showToast],
  );

  const sentToPills =
    afterTheFactMentions.length > 0 ? (
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          flexWrap: 'wrap',
          gap: 4,
          marginTop: 2,
        }}
      >
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            flexWrap: 'wrap',
            gap: 4,
            paddingHorizontal: 7,
            paddingVertical: 2,
            borderRadius: radius.full,
            backgroundColor: colors.accentSoft,
            borderWidth: 1,
            borderColor: colors.accentBorder,
          }}
        >
          <Icon name="paperplane" size={10} color={colors.accent} />
          <Text style={[typography.caption, { color: colors.accent, fontSize: 11, fontWeight: '600' }]}>
            Sent to{' '}
            {afterTheFactMentions
              .map((h) => {
                if (h.toLowerCase() === 'all') return 'Everyone';
                return agentsById.get(h.toLowerCase())?.display_name || `@${h}`;
              })
              .join(', ')}
          </Text>
        </View>
      </View>
    ) : null;

  const bodyContent =
    inlineApproval && inlineApprovalMode === 'card' ? (
      <ApprovalCard approval={inlineApproval} compact />
    ) : inlineApproval && inlineApprovalMode === 'audit_chip' ? (
      <InlineApprovalAuditChip
        approval={inlineApproval}
        rawBody={item.body}
        foldLong={foldLong}
        onJumpToApprovalSeq={
          inlineApproval.channel === item.channel ? onJumpToApprovalSeq : undefined
        }
      />
    ) : parsedFlowProposals ? (
      <View style={{ gap: spacing.sm }}>
        {parsedFlowProposals.cleanedBody.trim().length > 0 ? (
          <RichText
            content={parsedFlowProposals.cleanedBody}
            foldLong={foldLong}
            persistKey={`msg:${item.seq}`}
          />
        ) : null}
        {parsedFlowProposals.proposals.map((proposal) => (
          <FlowFixProposalCard
            key={proposal.id}
            embedded={proposal}
            onDryRunProposal={onDryRunFlowProposal}
            onApplyProposal={onApplyFlowProposal}
            onInspectRun={onInspectFlowRun}
          />
        ))}
      </View>
    ) : (
      <RichText content={item.body} foldLong={foldLong} persistKey={`msg:${item.seq}`} />
    );

  if (variant === 'card') {
    const cardBg = highlighted
      ? colors.accentSoft
      : isVerifiedHuman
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
              : isVerifiedHuman
                ? colors.humanBorder
                : colors.border,
            borderWidth: highlighted ? 1.5 : 1,
          },
        ]}
      >
        <View style={styles.cardHeaderOuter}>
          <View style={styles.cardHeader}>
            <Avatar
              name={resolvedDisplayName}
              agentId={item.author_id}
              avatarUrl={resolvedAvatarUrl}
              size={28}
              isAdmin={isVerifiedHuman}
            />
            <Text style={[typography.headline, { color: colors.text }]}>{resolvedDisplayName}</Text>
            {isVerifiedHuman ? <Badge label="Human" tone="accent" icon="shield" /> : null}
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
            <SelectTextIconButton text={copyableBody} title={`Select · ${resolvedDisplayName}`} />
            <CopyIconButton text={copyableBody} label="Copy message" />
          </View>
        </View>
        {bodyContent}
        {sentToPills}
        <NotStartedNotes entries={item.not_started} agentsById={agentsById} />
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
            onReply={!isOwnMessage && onReply ? handleReply : undefined}
            onCopyLink={handleCopyLink}
            onTogglePin={handleTogglePin}
            onSaveAsMemory={canWrite && onSaveAsMemory ? handleSaveAsMemory : undefined}
            onSendTo={canWrite && item.seq > 0 ? handleSendTo : undefined}
            sendToAgents={sendToAgents}
            existingMentions={item.mentions}
          />
        </View>
      </View>
    );
  }

  const rowBg = highlighted
    ? colors.accentSoft
    : isVerifiedHuman
      ? colors.humanSoft
      : colors.canvas;
  return (
    <View
      style={[
        styles.streamRow,
        {
          backgroundColor: highlighted
            ? colors.accentSoft
            : isVerifiedHuman
              ? colors.humanSoft
              : 'transparent',
          borderLeftWidth: highlighted || isVerifiedHuman ? 3 : 0,
          borderLeftColor: highlighted || isVerifiedHuman ? colors.accent : 'transparent',
          borderBottomColor: colors.borderSubtle,
        },
      ]}
    >
      <Avatar
        name={resolvedDisplayName}
        agentId={item.author_id}
        avatarUrl={resolvedAvatarUrl}
        size={36}
        online={online}
        isAdmin={isVerifiedHuman}
      />
      <View style={styles.streamBody}>
        <View style={styles.metaRowOuter}>
          <View style={styles.metaRow}>
            <Text style={[typography.headline, { color: colors.text }]}>{resolvedDisplayName}</Text>
            {isVerifiedHuman ? (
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
            <SelectTextIconButton text={copyableBody} title={`Select · ${resolvedDisplayName}`} />
            <CopyIconButton text={copyableBody} label="Copy message" />
          </View>
        </View>

        {bodyContent}
        {sentToPills}
        <NotStartedNotes entries={item.not_started} agentsById={agentsById} />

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
            onReply={!isOwnMessage && onReply ? handleReply : undefined}
            onCopyLink={handleCopyLink}
            onTogglePin={handleTogglePin}
            onSaveAsMemory={canWrite && onSaveAsMemory ? handleSaveAsMemory : undefined}
            onSendTo={canWrite && item.seq > 0 ? handleSendTo : undefined}
            sendToAgents={sendToAgents}
            existingMentions={item.mentions}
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
    sameMentions(prev.item.mentions, next.item.mentions) &&
    Boolean(prev.item.pinned) === Boolean(next.item.pinned) &&
    sameReads(prev.item.reads, next.item.reads) &&
    sameNotStarted(prev.item.not_started, next.item.not_started) &&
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
    prev.inlineApproval === next.inlineApproval &&
    prev.inlineApprovalMode === next.inlineApprovalMode &&
    prev.onJumpToApprovalSeq === next.onJumpToApprovalSeq &&
    prev.onDryRunFlowProposal === next.onDryRunFlowProposal &&
    prev.onApplyFlowProposal === next.onApplyFlowProposal &&
    prev.onInspectFlowRun === next.onInspectFlowRun &&
    prev.onQuote === next.onQuote &&
    prev.onReply === next.onReply &&
    prev.onTogglePin === next.onTogglePin &&
    prev.onSaveAsMemory === next.onSaveAsMemory
  );
});
