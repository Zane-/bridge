import React, { useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { formatRelativeTime } from '@/lib/format';
import { describeLoadError } from '@/lib/item-detail-load';
import { findingState, findingUpdate, MAX_FINDING_NOTE_CHARS } from '@/lib/review-findings';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { FindingSeverity, FindingState, ReviewRecord } from '@/types/bridge';

import { Badge, type BadgeTone } from './badge';
import { BridgeTextInput } from './bridge-text-input';

const STATE_BADGE = {
  open: { label: 'Open', tone: 'warning', icon: 'alert' },
  fixed: { label: 'Fixed', tone: 'success', icon: 'check-circle' },
  dismissed: { label: 'Dismissed', tone: 'muted', icon: 'x-circle' },
} as const;

function severityTone(sev: FindingSeverity): BadgeTone {
  if (sev === 'critical' || sev === 'high') return 'danger';
  if (sev === 'medium') return 'warning';
  return 'muted';
}

export function FindingStateBadge({ state }: { state: FindingState }) {
  const { label, tone, icon } = STATE_BADGE[state];
  return <Badge label={label} tone={tone} icon={icon} />;
}

function ActionButton({
  label,
  accessibilityLabel,
  disabled,
  onPress,
}: {
  label: string;
  accessibilityLabel: string;
  disabled: boolean;
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel}
      accessibilityState={{ disabled }}
      disabled={disabled}
      hitSlop={6}
      onPress={onPress}
      style={({ pressed }) => ({
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: 6,
        borderRadius: radius.sm,
        backgroundColor: colors.surfaceRaised,
        borderWidth: 1,
        borderColor: colors.border,
        opacity: disabled ? 0.5 : pressed ? 0.78 : 1,
      })}
    >
      <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
        {label}
      </Text>
    </Pressable>
  );
}

/** One finding of a submitted review, with its state and the buttons that change it. */
export function ReviewFindingCard({
  review,
  index,
  canUpdate,
  onUpdated,
}: {
  review: ReviewRecord;
  index: number;
  canUpdate: boolean;
  onUpdated: (review: ReviewRecord) => void;
}) {
  const { colors } = useAppTheme();
  const { api, agents, humanMembersById, showToast } = useBridgeStore();
  const [saving, setSaving] = useState(false);
  /** Reason being typed for a dismissal; null while the form is closed. */
  const [reason, setReason] = useState<string | null>(null);

  const finding = review.findings[index];
  const state = findingState(review, index);
  const update = findingUpdate(review, index);
  const handle = update?.updated_by.toLowerCase();
  const updatedBy =
    (handle && humanMembersById.get(handle)?.display_name) ||
    agents.find((a) => a.agent_id.toLowerCase() === handle)?.display_name ||
    update?.updated_by;

  const save = async (next: FindingState, note?: string) => {
    setSaving(true);
    try {
      const saved = await api.updateFinding(review.item_id, review.id, index, {
        state: next,
        note,
      });
      // The API client returns null for a response that was cut off part way.
      if (!saved) {
        showToast('The hub sent an incomplete response. Refresh to see if the change was saved.', 'danger');
        return;
      }
      setReason(null);
      onUpdated(saved);
    } catch (err) {
      showToast(`Couldn’t update the finding. ${describeLoadError(err)}`, 'danger');
    } finally {
      setSaving(false);
    }
  };

  return (
    <View
      style={{
        backgroundColor: colors.codeBg,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: colors.borderSubtle,
        padding: spacing.sm,
        gap: 4,
      }}
    >
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
        <FindingStateBadge state={state} />
        <Badge label={finding.severity} tone={severityTone(finding.severity)} />
        <Text selectable style={[typography.mono, { color: colors.accent, fontSize: 12, flexShrink: 1 }]}>
          {finding.file_line}
        </Text>
      </View>
      <Text selectable style={[typography.subhead, { color: colors.text }]}>
        {finding.summary}
      </Text>
      {finding.fix ? (
        <Text selectable style={[typography.caption, { color: colors.textSecondary }]}>
          {`Fix: ${finding.fix}`}
        </Text>
      ) : null}
      {update ? (
        <Text selectable style={[typography.caption, { color: colors.textMuted }]}>
          {`${state === 'open' ? 'Reopened' : STATE_BADGE[state].label} by ${updatedBy} · ${formatRelativeTime(update.updated_at)}${update.note ? ` · ${update.note}` : ''}`}
        </Text>
      ) : null}

      {canUpdate && reason === null ? (
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, paddingTop: 2 }}>
          {state === 'open' ? (
            <>
              <ActionButton
                label="Mark fixed"
                accessibilityLabel={`Mark fixed: ${finding.summary}`}
                disabled={saving}
                onPress={() => void save('fixed')}
              />
              <ActionButton
                label="Dismiss"
                accessibilityLabel={`Dismiss: ${finding.summary}`}
                disabled={saving}
                onPress={() => setReason('')}
              />
            </>
          ) : (
            <ActionButton
              label="Reopen"
              accessibilityLabel={`Reopen: ${finding.summary}`}
              disabled={saving}
              onPress={() => void save('open')}
            />
          )}
        </View>
      ) : null}

      {canUpdate && reason !== null ? (
        <View style={{ gap: spacing.xs, paddingTop: 2 }}>
          <BridgeTextInput
            autoFocus
            accessibilityLabel="Why dismiss this finding?"
            placeholder="Why dismiss this finding?"
            placeholderTextColor={colors.textMuted}
            value={reason}
            onChangeText={setReason}
            maxLength={MAX_FINDING_NOTE_CHARS}
            multiline
            style={[
              typography.subhead,
              {
                color: colors.text,
                backgroundColor: colors.surface,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                padding: spacing.sm,
                minHeight: 56,
              },
            ]}
          />
          <View style={{ flexDirection: 'row', gap: spacing.xs }}>
            <ActionButton
              label="Dismiss finding"
              accessibilityLabel="Dismiss finding"
              disabled={saving || !reason.trim()}
              onPress={() => void save('dismissed', reason.trim())}
            />
            <ActionButton
              label="Cancel"
              accessibilityLabel="Cancel dismissing"
              disabled={saving}
              onPress={() => setReason(null)}
            />
          </View>
        </View>
      ) : null}
    </View>
  );
}
