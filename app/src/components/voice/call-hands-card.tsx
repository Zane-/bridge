import React, { useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { isCallParticipantPresent } from '@/lib/voice';
import { describeHand, FLOOR_STATE_DISPLAY, getCallHands } from '@/lib/voice-hands';
import { useBridgeStore } from '@/state/bridge-store';
import { useVoiceStore } from '@/state/voice-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call } from '@/types/bridge';

/** The call's hand queue, in order, with Call on and Dismiss. */
export function CallHandsCard({ call, twoColumn }: { call: Call; twoColumn: boolean }) {
  const { colors } = useAppTheme();
  const { caller, showToast } = useBridgeStore();
  const { callOnAgent, dismissHand } = useVoiceStore();
  const [busy, setBusy] = useState<string | null>(null);

  const hands = getCallHands(call);
  // The hub takes these only from a person who is in the call.
  const inCall = isCallParticipantPresent(call, caller?.agent_id ?? '', 'human');

  const act = async (agentId: string, action: (id: string, agent: string) => Promise<Call>) => {
    setBusy(agentId);
    try {
      await action(call.id, agentId);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not reach the hub', 'danger');
    } finally {
      setBusy(null);
    }
  };

  const button = (label: string, agentId: string, onPress: () => void, primary = false) => {
    const disabled = !inCall || busy === agentId;
    return (
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`${label} ${agentId}`}
        accessibilityState={{ disabled }}
        disabled={disabled}
        onPress={onPress}
        style={({ pressed }) => ({
          minHeight: MIN_TOUCH_TARGET,
          justifyContent: 'center',
          paddingHorizontal: spacing.md,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: primary ? colors.accentBorder : colors.border,
          backgroundColor: primary ? colors.accentSoft : colors.surface,
          opacity: disabled ? 0.5 : pressed ? 0.8 : 1,
        })}
      >
        <Text
          style={[
            typography.caption,
            { color: primary ? colors.accent : colors.text, fontWeight: '700' },
          ]}
        >
          {label}
        </Text>
      </Pressable>
    );
  };

  return (
    <View
      style={{
        flex: twoColumn ? 1 : undefined,
        minWidth: 0,
        padding: spacing.md,
        borderRadius: radius.lg,
        backgroundColor: colors.surfaceRaised,
        borderWidth: 1,
        borderColor: colors.border,
        gap: spacing.sm + 2,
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
          Raised hands
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          {`${hands.length} waiting`}
        </Text>
      </View>

      {hands.length === 0 ? (
        <View
          style={{
            flex: twoColumn ? 1 : undefined,
            justifyContent: 'center',
            padding: spacing.md,
            borderRadius: radius.md,
            borderWidth: 1,
            borderStyle: 'dashed',
            borderColor: colors.border,
          }}
        >
          <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
            No agent has a hand up.
          </Text>
        </View>
      ) : (
        hands.map((hand, index) => {
          const { state, note, canCallOn } = describeHand(hand);
          const display = FLOOR_STATE_DISPLAY[state];
          return (
            <View
              key={hand.request_id}
              style={{
                padding: spacing.sm + 2,
                borderRadius: radius.md,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: state === 'hand_up' ? colors.warningBorder : colors.borderSubtle,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                <Text
                  style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
                >
                  {index + 1}
                </Text>
                <Avatar name={hand.agent_id} agentId={hand.agent_id} size={28} />
                <Text
                  numberOfLines={1}
                  style={[typography.subhead, { color: colors.text, fontWeight: '700', flex: 1 }]}
                >
                  {hand.agent_id}
                </Text>
                <Badge label={display.label} tone={display.tone} />
              </View>
              <Text
                numberOfLines={2}
                style={[
                  typography.caption,
                  { color: hand.stale ? colors.warning : colors.textSecondary, lineHeight: 17 },
                ]}
              >
                {note}
              </Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {canCallOn
                  ? button(
                      'Call on',
                      hand.agent_id,
                      () => void act(hand.agent_id, callOnAgent),
                      true,
                    )
                  : null}
                {button('Dismiss', hand.agent_id, () => void act(hand.agent_id, dismissHand))}
              </View>
            </View>
          );
        })
      )}

      {hands.length > 0 && !inCall ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Join the call to call on an agent.
        </Text>
      ) : null}
    </View>
  );
}
