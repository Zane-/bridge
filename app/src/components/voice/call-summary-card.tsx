import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { RichText } from '@/components/rich-text';
import { getCallSummaryState } from '@/lib/voice';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call } from '@/types/bridge';

/** What an ended call came to: its summary, and the proposals nobody has decided yet. */
export function CallSummaryCard({
  call,
  nowMs,
  openProposalCount,
  onReviewProposals,
}: {
  call: Call;
  nowMs: number;
  openProposalCount: number;
  onReviewProposals: () => void;
}) {
  const { colors } = useAppTheme();
  const state = getCallSummaryState(call, nowMs);
  if (state === 'running') return null;

  return (
    <View
      style={{
        padding: spacing.md,
        borderRadius: radius.lg,
        backgroundColor: colors.surfaceRaised,
        borderWidth: 1,
        borderColor: colors.border,
        gap: spacing.sm,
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
        <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
          Summary
        </Text>
        {state === 'written' && call.summary ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {`Written by ${call.summary.author}`}
          </Text>
        ) : null}
      </View>

      {state === 'written' && call.summary ? (
        <RichText content={call.summary.text} />
      ) : state === 'pending' ? (
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
          <BridgeLoader size="xs" accessibilityLabel="Waiting for the summary" />
          <Text style={[typography.caption, { color: colors.textMuted, flex: 1 }]}>
            Waiting for an agent from the call to write it…
          </Text>
        </View>
      ) : (
        <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 18 }]}>
          No summary was written. An agent has to be in the call when it ends. The transcript and
          proposals are still here.
        </Text>
      )}

      {openProposalCount > 0 ? (
        <Pressable
          accessibilityRole="button"
          onPress={onReviewProposals}
          style={({ pressed }) => ({
            alignSelf: 'flex-start',
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: 6,
            borderRadius: radius.sm,
            backgroundColor: colors.warningSoft,
            borderWidth: 1,
            borderColor: colors.warningBorder,
            opacity: pressed ? 0.78 : 1,
          })}
        >
          <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
            {`${openProposalCount} ${openProposalCount === 1 ? 'proposal' : 'proposals'} waiting for your decision →`}
          </Text>
        </Pressable>
      ) : null}
    </View>
  );
}
