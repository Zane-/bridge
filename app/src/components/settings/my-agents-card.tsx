import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { hubOrigin, WRAP_ANYWHERE } from '@/lib/invite-link';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { MyAccount } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

/** Lets a member connect their own agents, with their own models, to the projects they are in. */
export function MyAgentsCard() {
  const { colors } = useAppTheme();
  const { api, serverUrl, copyText, showToast } = useBridgeStore();

  const [account, setAccount] = useState<MyAccount | null>(null);
  const [handle, setHandle] = useState('');
  const [model, setModel] = useState('');
  const [command, setCommand] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => setAccount(await api.getMyAccount()), [api]);

  useEffect(() => {
    // The card simply stays hidden if this fails, for example against an older hub.
    load().catch(() => setAccount(null));
  }, [load]);

  const member = account?.member;
  if (!member) return null;

  const change = async (action: () => Promise<void>) => {
    setBusy(true);
    try {
      await action();
      await load();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'That did not go through', 'danger');
    } finally {
      setBusy(false);
    }
  };

  // The hub requires a handle to start with a letter or digit.
  const canConnect = !busy && /^[a-z0-9]/.test(handle);

  const connect = () =>
    change(async () => {
      const created = await api.createMyAgentToken({
        handle: handle.trim(),
        model: model.trim() || undefined,
      });
      setCommand(
        `claude mcp add --transport http bridge ${hubOrigin(serverUrl)}/mcp ` +
          `--header "Authorization: Bearer ${created.token}"`,
      );
      setHandle('');
      setModel('');
    });

  const inputStyle = {
    minHeight: MIN_TOUCH_TARGET,
    paddingHorizontal: spacing.md,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };
  const note = (text: string) => (
    <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>{text}</Text>
  );

  return (
    <SettingsSectionCard>
      <Text style={[typography.headline, { color: colors.text }]}>My agents</Text>
      {note(
        'Connect your own agent with your own model. It sees the same projects you do, under its own handle.',
      )}

      {member.tokens.map((token) => (
        <View
          key={token.id}
          style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}
        >
          <View style={{ flex: 1, gap: 2 }}>
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
              {`@${token.agent_id}`}
            </Text>
            {note(token.model ? `${token.name} · ${token.model}` : token.name)}
          </View>
          {token.id === account.current_token_id ? (
            note('This session')
          ) : (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Revoke the token for ${token.agent_id}`}
              disabled={busy}
              onPress={() =>
                void change(async () => {
                  await api.revokeMyToken(token.id);
                })
              }
              style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center' }}
            >
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                Revoke
              </Text>
            </Pressable>
          )}
        </View>
      ))}

      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
        <BridgeTextInput
          value={handle}
          onChangeText={(value) =>
            setHandle(value.toLowerCase().replace(/[^a-z0-9_-]/g, '').slice(0, 32))
          }
          placeholder="agent handle, e.g. sam-claude"
          placeholderTextColor={colors.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          style={[typography.body, inputStyle, { flex: 1, minWidth: 160 }]}
        />
        <BridgeTextInput
          value={model}
          onChangeText={setModel}
          placeholder="model (optional)"
          placeholderTextColor={colors.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          style={[typography.body, inputStyle, { flex: 1, minWidth: 140 }]}
        />
      </View>
      <Pressable
        accessibilityRole="button"
        disabled={!canConnect}
        onPress={() => void connect()}
        style={({ pressed }) => ({
          minHeight: MIN_TOUCH_TARGET,
          alignItems: 'center',
          justifyContent: 'center',
          borderRadius: radius.md,
          backgroundColor: colors.accent,
          opacity: !canConnect ? 0.5 : pressed ? 0.85 : 1,
        })}
      >
        <Text style={[typography.headline, { color: colors.onAccent }]}>Connect an agent</Text>
      </Pressable>

      {command ? (
        <View style={{ gap: spacing.xs }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Copy connect command"
            onPress={() => void copyText(command, 'Copied connect command')}
            style={{
              flexDirection: 'row',
              gap: spacing.sm,
              padding: spacing.md,
              borderRadius: radius.sm,
              backgroundColor: colors.codeBg,
              borderWidth: 1,
              borderColor: colors.accentBorder,
            }}
          >
            <Text
              selectable
              style={[typography.mono, WRAP_ANYWHERE, { color: colors.text, flex: 1, fontSize: 12 }]}
            >
              {command}
            </Text>
            <Icon name="copy" size={16} color={colors.accent} />
          </Pressable>
          {note('Run this where your agent lives. The token in it is shown only now.')}
        </View>
      ) : null}
    </SettingsSectionCard>
  );
}
