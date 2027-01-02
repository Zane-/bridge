import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { useVoiceStore } from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call } from '@/types/bridge';

/** The hub owner's switch, in a running call's options, for whether its agents only read. */
export function CallActionsRow({ call }: { call: Call }) {
  const { colors } = useAppTheme();
  const { showToast } = useBridgeStore();
  const { setCallActions } = useVoiceStore();
  const [saving, setSaving] = React.useState(false);
  const on = Boolean(call.agents_can_act);
  const fixed = Boolean(call.actions_fixed);
  const disabled = saving || fixed;
  // With Settings deciding, a teammate in the call still turns actions off.
  const explanation = fixed
    ? on
      ? 'On in every call, set in Settings'
      : 'Off: set in Settings, or a teammate joined'
    : on
      ? 'They post and file tasks when asked'
      : 'Off: they only read';

  const toggle = async () => {
    setSaving(true);
    try {
      await setCallActions(call.id, !on);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not change agent actions', 'danger');
    } finally {
      setSaving(false);
    }
  };

  return (
    <Pressable
      accessibilityRole="switch"
      accessibilityLabel="Agents can act"
      accessibilityState={{ checked: on, disabled }}
      aria-checked={on}
      disabled={disabled}
      onPress={() => void toggle()}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: spacing.sm + 2,
        paddingHorizontal: spacing.md,
        paddingVertical: spacing.sm + 4,
        borderBottomWidth: 1,
        borderBottomColor: colors.borderSubtle,
        backgroundColor: pressed ? colors.neutralSoft : 'transparent',
        opacity: saving ? 0.55 : 1,
      })}
    >
      <Icon name="sparkles" size={16} color={on ? colors.accent : colors.textSecondary} />
      <View style={{ flex: 1, gap: 1 }}>
        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
          Agents can act
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>
          {explanation}
        </Text>
      </View>
      <View
        style={{
          paddingHorizontal: 8,
          paddingVertical: 2,
          borderRadius: radius.full,
          borderWidth: 1,
          borderColor: on ? colors.accentBorder : colors.neutralBorder,
          backgroundColor: on ? colors.accentSoft : colors.neutralSoft,
        }}
      >
        <Text
          style={[
            typography.caption,
            { color: on ? colors.accent : colors.textSecondary, fontWeight: '700', fontSize: 11 },
          ]}
        >
          {on ? 'On' : 'Off'}
        </Text>
      </View>
    </Pressable>
  );
}
