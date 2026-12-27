import React, { useEffect, useState } from 'react';
import { ActivityIndicator, Pressable, Text, TextInput, View } from 'react-native';

import { Badge } from '@/components/badge';
import { browserHasPasskeys, createProofKey } from '@/lib/passkey';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ApprovalProofInfo } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

function describeMode(info: ApprovalProofInfo): string {
  if (!info.enabled) {
    return 'Off. Cards are decided without a passkey.';
  }
  if (info.required) {
    return 'Required. The hub refuses an approval without a listed passkey.';
  }
  return 'On, but optional. A card shows whether its approval was confirmed with a passkey.';
}

/** Shows how approvals are confirmed, and makes the config text for a new passkey. */
export function ApprovalProofSettings() {
  const { colors } = useAppTheme();
  const { api, caller, copyText } = useBridgeStore();
  const [info, setInfo] = useState<ApprovalProofInfo | null>(null);
  const [label, setLabel] = useState('');
  const [busy, setBusy] = useState(false);
  const [configText, setConfigText] = useState('');
  const [problem, setProblem] = useState('');

  const isAdmin = caller?.role === 'admin';

  useEffect(() => {
    let active = true;
    api.approvalProofInfo().then(
      (next) => {
        if (active) setInfo(next);
      },
      (err: unknown) => {
        if (active) setProblem(err instanceof Error ? err.message : 'Could not load this setting');
      },
    );
    return () => {
      active = false;
    };
  }, [api]);

  const handleCreate = async () => {
    const trimmed = label.trim();
    if (!info || !trimmed || busy) return;
    setBusy(true);
    setProblem('');
    try {
      const created = await createProofKey(api, info, trimmed);
      setConfigText(created.config_toml);
    } catch (err) {
      setProblem(err instanceof Error ? err.message : 'Could not create the passkey');
    } finally {
      setBusy(false);
    }
  };

  const createDisabled = busy || !label.trim();

  return (
    <SettingsSectionCard>
      <Text style={[typography.caption, { color: colors.textMuted }]}>
        PASSKEY FOR APPROVAL CARDS
      </Text>
      {info ? (
        <Text style={[typography.subhead, { color: colors.textSecondary }]}>
          {describeMode(info)}
        </Text>
      ) : null}
      {info && info.keys.length > 0 ? (
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
          {info.keys.map((key) => (
            <Badge
              key={key.fingerprint}
              label={`${key.label} · ${key.fingerprint.slice(0, 15)}`}
              tone="neutral"
              icon="lock"
            />
          ))}
        </View>
      ) : null}

      {info && isAdmin && browserHasPasskeys() ? (
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            A new passkey counts only after you add its text to the hub&apos;s config file and
            restart the hub.
          </Text>
          <View style={{ flexDirection: 'row', gap: spacing.sm, alignItems: 'center' }}>
            <TextInput
              value={label}
              onChangeText={setLabel}
              placeholder="Name, such as MacBook"
              placeholderTextColor={colors.textMuted}
              accessibilityLabel="Name for the passkey"
              editable={!busy}
              style={{
                flex: 1,
                minWidth: 0,
                minHeight: MIN_TOUCH_TARGET,
                backgroundColor: colors.canvas,
                color: colors.text,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                paddingHorizontal: spacing.md,
                fontSize: 13,
              }}
            />
            <Pressable
              accessibilityRole="button"
              disabled={createDisabled}
              onPress={() => void handleCreate()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: createDisabled ? 0.45 : pressed ? 0.8 : 1,
              })}
            >
              {busy ? <ActivityIndicator size="small" color={colors.onAccent} /> : null}
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Create passkey
              </Text>
            </Pressable>
          </View>
        </View>
      ) : null}

      {configText ? (
        <View style={{ gap: spacing.sm }}>
          <Text
            selectable
            style={[
              typography.mono,
              {
                color: colors.text,
                fontSize: 12,
                padding: spacing.md,
                borderRadius: radius.sm,
                backgroundColor: colors.codeBg,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
              },
            ]}
          >
            {configText}
          </Text>
          <Pressable
            accessibilityRole="button"
            onPress={() => void copyText(configText, 'Copied config text')}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              Copy config text
            </Text>
          </Pressable>
        </View>
      ) : null}
      {problem ? (
        <Text style={[typography.caption, { color: colors.danger }]}>{problem}</Text>
      ) : null}
    </SettingsSectionCard>
  );
}
