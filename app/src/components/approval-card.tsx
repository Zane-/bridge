import React, { useState } from 'react';
import { ActivityIndicator, Pressable, Text, TextInput, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { Icon } from '@/components/icon';
import { formatRelativeTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ApprovalRequest, ApprovalState } from '@/types/bridge';

function approvalTone(state: ApprovalState): BadgeTone {
  switch (state) {
    case 'approved':
    case 'decided':
      return 'success';
    case 'rejected':
      return 'danger';
    case 'pending':
      return 'warning';
    default:
      return 'neutral';
  }
}

function approvalLabel(state: ApprovalState): string {
  switch (state) {
    case 'pending':
      return 'Needs decision';
    case 'approved':
      return 'Approved';
    case 'rejected':
      return 'Rejected';
    case 'decided':
      return 'Decided';
    case 'cancelled':
      return 'Cancelled';
    case 'expired':
      return 'Expired';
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

  const handleDecide = async (option: string) => {
    if (busyOption) return;
    setBusyOption(option);
    try {
      await decideApproval(approval.id, option, note.trim() || undefined);
      setNote('');
    } catch (err) {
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
      {/* Header: Title + Status Badge */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'flex-start',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
          <Text numberOfLines={2} style={[typography.headline, { color: colors.text }]}>
            {approval.title}
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs }}>
            <Text style={[typography.mono, { color: colors.accent, fontSize: 12 }]}>
              {approval.action_kind}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>·</Text>
            <Text numberOfLines={1} style={[typography.mono, { color: colors.textSecondary, fontSize: 12, flexShrink: 1 }]}>
              {approval.target}
            </Text>
          </View>
        </View>
        <Badge
          label={approvalLabel(approval.state)}
          tone={approvalTone(approval.state)}
          icon={isPending ? 'alert' : approval.state === 'approved' || approval.state === 'decided' ? 'check' : undefined}
        />
      </View>

      {/* Details */}
      {approval.details ? (
        <Text
          numberOfLines={compact ? 3 : 6}
          style={[typography.subhead, { color: colors.textSecondary }]}
        >
          {approval.details}
        </Text>
      ) : null}

      {/* Requester metadata */}
      <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Avatar
            name={requester?.display_name || approval.requester_id}
            agentId={approval.requester_id}
            avatarUrl={requester?.avatar_url}
            size={20}
          />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
            {`${requester?.display_name || approval.requester_id} · ${formatRelativeTime(approval.created_at)}`}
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

      {/* Pending decision controls — strictly requires signed-in Admin */}
      {isPending && isAdmin ? (
        <View style={{ gap: spacing.sm, marginTop: 2 }}>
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
            {approval.options.map((opt) => {
              const lower = opt.toLowerCase();
              const isApprove = lower === 'approve';
              const isReject = lower === 'reject';
              const isBusy = busyOption === opt;
              return (
                <Pressable
                  key={opt}
                  accessibilityRole="button"
                  disabled={busyOption !== null}
                  onPress={() => void handleDecide(opt)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    paddingHorizontal: spacing.md,
                    paddingVertical: 8,
                    borderRadius: radius.sm,
                    backgroundColor: isApprove
                      ? colors.accent
                      : isReject
                        ? colors.dangerSoft
                        : colors.surface,
                    borderWidth: 1,
                    borderColor: isApprove
                      ? colors.accent
                      : isReject
                        ? colors.dangerBorder
                        : colors.border,
                    opacity: busyOption !== null ? 0.55 : pressed ? 0.8 : 1,
                  })}
                >
                  {isBusy ? (
                    <ActivityIndicator
                      size="small"
                      color={isApprove ? colors.onAccent : colors.text}
                    />
                  ) : null}
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: isApprove
                          ? colors.onAccent
                          : isReject
                            ? colors.danger
                            : colors.text,
                        fontWeight: '700',
                      },
                    ]}
                  >
                    {opt}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        </View>
      ) : isPending ? (
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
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
              ? `Decision: ${approval.decision}${approval.decided_by ? ` by ${approval.decided_by}` : ''}`
              : approvalLabel(approval.state)}
          </Text>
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
