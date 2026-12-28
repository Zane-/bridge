import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';
import Animated, { FadeInDown } from 'react-native-reanimated';

import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import {
  clearLaunchInvite,
  extractInviteCode,
  launchInviteCode,
  ROLE_LABELS,
  ROLE_SUMMARIES,
  WRAP_ANYWHERE,
} from '@/lib/invite-link';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { InvitePreview, RedeemedInvite } from '@/types/bridge';

import { Icon } from './icon';

/** Joining a hub with an invite: check the code, pick a handle, keep the token. */
export function JoinPanel({
  serverUrl,
  onHoldingToken,
}: {
  serverUrl: string;
  /** `true` from the moment a token is requested: leaving this panel would lose it for good. */
  onHoldingToken: (holding: boolean) => void;
}) {
  const { colors } = useAppTheme();
  const { api, signIn, copyText } = useBridgeStore();
  const isWeb = Platform.OS === 'web';
  const target = isWeb ? undefined : serverUrl.trim().replace(/\/+$/, '');

  const [codeInput, setCodeInput] = useState(() => launchInviteCode() ?? '');
  const [preview, setPreview] = useState<InvitePreview | null>(null);
  const [handle, setHandle] = useState('');
  const [name, setName] = useState('');
  const [joined, setJoined] = useState<RedeemedInvite | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(async (action: () => Promise<void>) => {
    setError(null);
    setBusy(true);
    try {
      await action();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Something went wrong');
    } finally {
      setBusy(false);
    }
  }, []);

  const check = () =>
    run(async () => {
      if (!isWeb && !target) throw new Error('Enter the hub server URL first');
      setPreview(await api.previewInvite(extractInviteCode(codeInput), target));
    });

  // A link already carries the code, so show what it offers without another tap.
  const checkedLaunchCode = useRef(false);
  useEffect(() => {
    const code = launchInviteCode();
    if (!code || checkedLaunchCode.current) return;
    checkedLaunchCode.current = true;
    void run(async () => setPreview(await api.previewInvite(code, target)));
  }, [api, run, target]);

  const join = () =>
    run(async () => {
      onHoldingToken(true);
      let result: RedeemedInvite;
      try {
        result = await api.redeemInvite(
          { code: extractInviteCode(codeInput), handle: handle.trim(), display_name: name.trim() },
          target,
        );
      } catch (err) {
        onHoldingToken(false);
        throw err;
      }
      clearLaunchInvite();
      setJoined(result);
    });

  const inputStyle = {
    minHeight: MIN_TOUCH_TARGET,
    backgroundColor: colors.canvas,
    color: colors.text,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radius.md,
    paddingHorizontal: spacing.md,
  };
  const label = (text: string) => (
    <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
      {text}
    </Text>
  );

  const primary = (text: string, onPress: () => void, disabled: boolean) => (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={text}
      disabled={disabled || busy}
      onPress={onPress}
      style={({ pressed }) => ({
        minHeight: 48,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        backgroundColor: colors.accent,
        alignItems: 'center',
        justifyContent: 'center',
        opacity: disabled || busy ? 0.55 : pressed ? 0.85 : 1,
      })}
    >
      {busy ? (
        <BridgeLoader size="sm" color={colors.onAccent} accessibilityLabel={text} />
      ) : (
        <Text style={[typography.headline, { color: colors.onAccent }]}>{text}</Text>
      )}
    </Pressable>
  );

  if (joined) {
    return (
      <Animated.View entering={FadeInDown} style={{ gap: spacing.md }}>
        <Text style={[typography.headline, { color: colors.text, textAlign: 'center' }]}>
          {`Welcome aboard, @${joined.handle}`}
        </Text>
        <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
          This is your sign-in token. Save it now: it is shown once, and you need it to sign in
          again or on another device.
        </Text>
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Copy sign-in token"
          onPress={() => void copyText(joined.token, 'Copied sign-in token')}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
            padding: spacing.md,
            borderRadius: radius.sm,
            backgroundColor: colors.codeBg,
            borderWidth: 1,
            borderColor: colors.accentBorder,
            opacity: pressed ? 0.8 : 1,
          })}
        >
          <Text
            selectable
            style={[typography.mono, WRAP_ANYWHERE, { color: colors.text, flex: 1, fontSize: 12 }]}
          >
            {joined.token}
          </Text>
          <Icon name="copy" size={16} color={colors.accent} />
        </Pressable>
        {error ? (
          <Text selectable style={[typography.subhead, { color: colors.danger }]}>
            {error}
          </Text>
        ) : null}
        {primary(
          'I saved it — open Bridge',
          () => void run(() => signIn({ serverUrl: target, token: joined.token })),
          false,
        )}
      </Animated.View>
    );
  }

  return (
    <View style={{ gap: spacing.md }}>
      <View style={{ gap: 6 }}>
        {label('INVITE LINK OR CODE')}
        <BridgeTextInput
          value={codeInput}
          onChangeText={(value) => {
            setCodeInput(value);
            setPreview(null);
          }}
          placeholder="Paste your invite"
          placeholderTextColor={colors.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          onSubmitEditing={() => void check()}
          style={[typography.mono, inputStyle]}
        />
      </View>

      {preview ? (
        <Animated.View entering={FadeInDown} style={{ gap: spacing.md }}>
          <View
            style={{
              gap: 4,
              padding: spacing.md,
              borderRadius: radius.md,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
            }}
          >
            <Text style={[typography.headline, { color: colors.text }]}>
              {`Join ${preview.project_name} as ${ROLE_LABELS[preview.role]}`}
            </Text>
            <Text style={[typography.caption, { color: colors.textSecondary }]}>
              {ROLE_SUMMARIES[preview.role]}
            </Text>
          </View>
          <View style={{ gap: 6 }}>
            {label('HANDLE (HOW PEOPLE @MENTION YOU)')}
            <BridgeTextInput
              value={handle}
              onChangeText={(value) =>
                setHandle(value.toLowerCase().replace(/[^a-z0-9_-]/g, '').slice(0, 32))
              }
              placeholder="sam"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              style={[typography.body, inputStyle]}
            />
          </View>
          <View style={{ gap: 6 }}>
            {label('DISPLAY NAME (OPTIONAL)')}
            <BridgeTextInput
              value={name}
              onChangeText={setName}
              placeholder="Sam Rivera"
              placeholderTextColor={colors.textMuted}
              maxLength={60}
              onSubmitEditing={() => void join()}
              style={[typography.body, inputStyle]}
            />
          </View>
        </Animated.View>
      ) : null}

      {error ? (
        <Text selectable style={[typography.subhead, { color: colors.danger }]}>
          {error}
        </Text>
      ) : null}

      {preview
        ? primary('Join', () => void join(), !/^[a-z0-9]/.test(handle))
        : primary('Check invite', () => void check(), !codeInput.trim())}
    </View>
  );
}
