import React, { useMemo, useState } from 'react';
import { ActivityIndicator, Pressable, Text, TextInput, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { Icon } from '@/components/icon';
import { formatRelativeTime } from '@/lib/format';
import { PasskeyError } from '@/lib/passkey';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ApprovalOption, ApprovalProofSummary, ApprovalRequest } from '@/types/bridge';

const COLLAPSE_CHAR_THRESHOLD = 240;
const COLLAPSE_LINE_THRESHOLD = 5;

function resolveOptionSpecs(approval: ApprovalRequest): ApprovalOption[] {
  if (approval.option_specs && approval.option_specs.length > 0) {
    return approval.option_specs;
  }
  return approval.options.map((label) => ({
    label,
    approves: label.toLowerCase() === 'approve',
  }));
}

function approvalBadgeInfo(approval: ApprovalRequest): {
  label: string;
  tone: BadgeTone;
  icon?: 'alert' | 'check';
} {
  switch (approval.state) {
    case 'pending':
      return { label: 'Needs decision', tone: 'warning', icon: 'alert' };
    case 'approved':
      return {
        label: approval.decision || 'Approved',
        tone: 'success',
        icon: 'check',
      };
    case 'rejected':
      return {
        label: approval.decision || 'Rejected',
        tone: 'danger',
      };
    case 'decided':
      // Legacy neutral decided cards never show green/check so a non-approving choice cannot
      // be mistaken for an approval.
      return {
        label: approval.decision || 'Decided',
        tone: 'neutral',
      };
    case 'cancelled':
      return { label: 'Cancelled', tone: 'neutral' };
    case 'expired':
      return { label: 'Expired', tone: 'neutral' };
  }
}

function proofBadgeInfo(proof: ApprovalProofSummary): { label: string; tone: BadgeTone } {
  switch (proof.verification_status) {
    case 'verified':
      return { label: 'Confirmed with passkey', tone: 'success' };
    case 'unproven':
      return { label: 'No passkey', tone: 'neutral' };
    case 'invalid':
      return { label: 'Passkey does not match', tone: 'danger' };
    case 'key_not_pinned':
      return { label: 'Passkey not listed', tone: 'warning' };
  }
}

export function ApprovalCard({
  approval,
  compact = false,
  onNavigate,
}: {
  approval: ApprovalRequest;
  compact?: boolean;
  onNavigate?: () => void;
}) {
  const { colors } = useAppTheme();
  const { agents, caller, decideApproval, cancelApproval, showToast } = useBridgeStore();
  const [note, setNote] = useState('');
  const [busyOption, setBusyOption] = useState<string | null>(null);
  const [skippableOption, setSkippableOption] = useState<string | null>(null);
  const [detailsExpanded, setDetailsExpanded] = useState(false);

  const requester = agents.find(
    (a) => a.agent_id.toLowerCase() === approval.requester_id.toLowerCase(),
  );
  const isPending = approval.state === 'pending';
  const isAdmin = caller?.role === 'admin';
  const canCancel =
    isPending &&
    (isAdmin ||
      (caller?.agent_id &&
        caller.agent_id.toLowerCase() === approval.requester_id.toLowerCase()));

  const optionSpecs = useMemo(() => resolveOptionSpecs(approval), [approval]);
  const badge = useMemo(() => approvalBadgeInfo(approval), [approval]);
  // Refusing never needs a passkey, so only an approval says whether it had one.
  const proofBadge =
    approval.proof && approval.decision_approved ? proofBadgeInfo(approval.proof) : null;

  const detailsTrimmed = approval.details.trim();
  const detailsNeedExpansion =
    detailsTrimmed.length > COLLAPSE_CHAR_THRESHOLD ||
    detailsTrimmed.split('\n').length > COLLAPSE_LINE_THRESHOLD;
  const detailsCurrentlyCut = detailsNeedExpansion && !detailsExpanded;
  const decisionLockedByCutDetails = isPending && detailsCurrentlyCut;

  const handleDecide = async (option: string, approves: boolean, skipPasskey = false) => {
    if (busyOption || decisionLockedByCutDetails) return;
    setBusyOption(option);
    setSkippableOption(null);
    try {
      await decideApproval(approval.id, option, note.trim() || undefined, {
        actionKind: approval.action_kind,
        approves,
        skipPasskey,
      });
      setNote('');
    } catch (err) {
      if (err instanceof PasskeyError && err.canSkip) setSkippableOption(option);
      showToast(err instanceof Error ? err.message : 'Failed to record decision', 'danger');
    } finally {
      setBusyOption(null);
    }
  };

  const handleCancel = async () => {
    if (busyOption) return;
    setBusyOption('__cancel__');
    try {
      await cancelApproval(approval.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to cancel request', 'danger');
    } finally {
      setBusyOption(null);
    }
  };

  return (
    <View
      style={{
        backgroundColor: colors.surfaceRaised,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: isPending ? colors.warningBorder : colors.border,
        padding: compact ? spacing.md : spacing.lg,
        gap: spacing.sm,
      }}
    >
      {/* Header: Full Title + Full Action + Full Target (NEVER truncated) + Honest Status Badge */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'flex-start',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
          <Text style={[typography.headline, { color: colors.text }]}>{approval.title}</Text>
          <View style={{ gap: 2 }}>
            <Text style={[typography.mono, { color: colors.accent, fontSize: 12 }]}>
              {`Action: ${approval.action_kind}`}
            </Text>
            <Text style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
              {`Target: ${approval.target}`}
            </Text>
          </View>
        </View>
        <View style={{ alignItems: 'flex-end', gap: 4 }}>
          <Badge label={badge.label} tone={badge.tone} icon={badge.icon} />
          {proofBadge ? <Badge label={proofBadge.label} tone={proofBadge.tone} /> : null}
          {approval.used_at ? <Badge label="Used" tone="neutral" /> : null}
        </View>
      </View>

      {/* Details — expandable whenever long; deciding is gated until full details are expanded */}
      {detailsTrimmed ? (
        <View style={{ gap: 6 }}>
          <Text
            numberOfLines={detailsCurrentlyCut ? 4 : undefined}
            style={[typography.subhead, { color: colors.textSecondary }]}
          >
            {detailsTrimmed}
          </Text>
          {detailsNeedExpansion ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => setDetailsExpanded((prev) => !prev)}
              style={{
                alignSelf: 'flex-start',
                paddingHorizontal: spacing.sm,
                paddingVertical: 4,
                borderRadius: radius.sm,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                {detailsExpanded
                  ? 'Collapse details'
                  : isPending
                    ? 'Show full details (required before deciding)'
                    : 'Show full details'}
              </Text>
            </Pressable>
          ) : null}
        </View>
      ) : null}

      {/* Requester, ID & Expiry metadata */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          flexWrap: 'wrap',
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Avatar
            name={requester?.display_name || approval.requester_id}
            agentId={approval.requester_id}
            avatarUrl={requester?.avatar_url}
            size={20}
          />
          <Text style={[typography.caption, { color: colors.textMuted, flexShrink: 1 }]}>
            {`${requester?.display_name || approval.requester_id} · ${formatRelativeTime(approval.created_at)} · ${approval.id.slice(0, 12)}`}
          </Text>
        </View>
        {onNavigate ? (
          <Pressable onPress={onNavigate}>
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
              Open
            </Text>
          </Pressable>
        ) : null}
      </View>

      {/* Pending decision controls — strictly requires signed-in Admin and un-truncated details */}
      {isPending && isAdmin ? (
        <View style={{ gap: spacing.sm, marginTop: 2 }}>
          {decisionLockedByCutDetails ? (
            <View
              style={{
                paddingHorizontal: spacing.sm,
                paddingVertical: 6,
                borderRadius: radius.sm,
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.warning, fontWeight: '600' }]}>
                Expand full details above to review everything before deciding.
              </Text>
            </View>
          ) : null}
          <TextInput
            value={note}
            onChangeText={setNote}
            placeholder="Optional note…"
            placeholderTextColor={colors.textMuted}
            editable={busyOption === null}
            style={{
              backgroundColor: colors.canvas,
              color: colors.text,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              paddingHorizontal: spacing.md,
              paddingVertical: 8,
              fontSize: 13,
            }}
          />
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {optionSpecs.map((spec) => {
              const isBusy = busyOption === spec.label;
              const disabled = busyOption !== null || decisionLockedByCutDetails;
              return (
                <Pressable
                  key={spec.label}
                  accessibilityRole="button"
                  disabled={disabled}
                  onPress={() => void handleDecide(spec.label, spec.approves)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    paddingHorizontal: spacing.md,
                    paddingVertical: 8,
                    borderRadius: radius.sm,
                    backgroundColor: spec.approves ? colors.accent : colors.dangerSoft,
                    borderWidth: 1,
                    borderColor: spec.approves ? colors.accent : colors.dangerBorder,
                    opacity: disabled ? 0.45 : pressed ? 0.8 : 1,
                  })}
                >
                  {isBusy ? (
                    <ActivityIndicator
                      size="small"
                      color={spec.approves ? colors.onAccent : colors.danger}
                    />
                  ) : null}
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: spec.approves ? colors.onAccent : colors.danger,
                        fontWeight: '700',
                      },
                    ]}
                  >
                    {spec.label}
                  </Text>
                </Pressable>
              );
            })}
          </View>
          {skippableOption ? (
            <Pressable
              accessibilityRole="button"
              disabled={busyOption !== null || decisionLockedByCutDetails}
              onPress={() => void handleDecide(skippableOption, true, true)}
              style={{ alignSelf: 'flex-start', paddingVertical: 4 }}
            >
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                {`Choose "${skippableOption}" without a passkey`}
              </Text>
            </Pressable>
          ) : null}
        </View>
      ) : isPending ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
            <Icon name="lock" size={12} color={colors.textMuted} />
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Requires signed-in admin to decide
            </Text>
          </View>
          {canCancel ? (
            <Pressable
              accessibilityRole="button"
              disabled={busyOption !== null}
              onPress={() => void handleCancel()}
              style={{
                paddingHorizontal: spacing.sm,
                paddingVertical: 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary }]}>Cancel</Text>
            </Pressable>
          ) : null}
        </View>
      ) : (
        <View style={{ gap: 2 }}>
          <Text style={[typography.caption, { color: colors.textSecondary }]}>
            {approval.decision
              ? `Decision: ${approval.decision} (${approval.decision_approved ? 'approves' : 'does not approve'})${approval.decided_by ? ` by ${approval.decided_by}` : ''}`
              : badge.label}
          </Text>
          {approval.used_at ? (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {`Consumed${approval.used_by ? ` by ${approval.used_by}` : ''} · ${formatRelativeTime(approval.used_at)}`}
            </Text>
          ) : null}
          {approval.decision_note ? (
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {`Note: ${approval.decision_note}`}
            </Text>
          ) : null}
        </View>
      )}
    </View>
  );
}
