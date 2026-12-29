import { Image } from 'expo-image';
import React, { useState } from 'react';
import {
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { BridgeLoader } from '@/components/bridge-loader';
import { JoinPanel } from '@/components/join-panel';
import { ApiError } from '@/lib/api';
import { launchInviteCode } from '@/lib/invite-link';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

import { Icon } from './icon';

const BRIDGE_EMBLEM = require('@/assets/images/bridge.png');

/** Says what to do next, instead of the raw HTTP or network error. */
function signInErrorText(err: unknown): string {
  if (err instanceof ApiError) {
    if (err.status === 401) {
      return 'That token did not work. Check that you copied all of it, or ask the person who runs this hub for a new one.';
    }
    return err.message;
  }
  const detail = err instanceof Error && err.message ? ` (${err.message})` : '';
  return `Could not finish signing in. Check that the hub is running and that you are on its network, then try again.${detail}`;
}

export function AuthGate() {
  const { colors } = useAppTheme();
  const { serverUrl, authError, signIn } = useBridgeStore();
  const insets = useSafeAreaInsets();
  const isWeb = Platform.OS === 'web';

  const [urlInput, setUrlInput] = useState(serverUrl || '');
  const [joining, setJoining] = useState(() => launchInviteCode() !== null);
  const [holdingToken, setHoldingToken] = useState(false);
  const [tokenInput, setTokenInput] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  const errorText =
    localError || (authError ? `Could not connect to the hub: ${authError}` : null);

  const handleConnect = async () => {
    if (submitting) return;
    if (!isWeb && !urlInput.trim()) {
      setLocalError('Enter the hub address first, for example https://your-mac.ts.net.');
      return;
    }
    if (!tokenInput.trim()) {
      setLocalError('Paste your sign-in token first. It starts with brg_.');
      return;
    }
    setLocalError(null);
    setSubmitting(true);
    try {
      await signIn({
        serverUrl: isWeb ? undefined : urlInput,
        token: tokenInput,
      });
      setTokenInput('');
    } catch (err) {
      setLocalError(signInErrorText(err));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <KeyboardAvoidingView
      behavior={Platform.OS === 'ios' ? 'padding' : undefined}
      style={{ flex: 1, backgroundColor: colors.canvas }}
    >
      <ScrollView
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={{
          flexGrow: 1,
          justifyContent: 'center',
          alignItems: 'center',
          paddingTop: insets.top + spacing.xl,
          paddingBottom: insets.bottom + spacing.xl,
          paddingHorizontal: spacing.lg,
        }}
      >
        <View
          style={{
            width: '100%',
            maxWidth: 420,
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            padding: spacing.xl,
            gap: spacing.lg,
            boxShadow: colors.shadowCard,
          }}
        >
          <View style={{ alignItems: 'center', gap: spacing.md }}>
            <Image
              source={BRIDGE_EMBLEM}
              style={{ width: 64, height: 64, borderRadius: 16 }}
              contentFit="cover"
            />
            <View style={{ alignItems: 'center', gap: 4 }}>
              <Text style={[typography.hero, { color: colors.text }]}>Bridge</Text>
              <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
                {joining
                  ? 'You have been invited to build with a team on this hub.'
                  : isWeb
                    ? 'Paste your sign-in token to open this hub.'
                    : 'Enter your hub address and sign-in token.'}
              </Text>
            </View>
          </View>

          <View style={{ gap: spacing.md }}>
            {!isWeb ? (
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  HUB ADDRESS
                </Text>
                <BridgeTextInput
                  value={urlInput}
                  onChangeText={setUrlInput}
                  placeholder="https://your-mac.ts.net"
                  placeholderTextColor={colors.textMuted}
                  autoCapitalize="none"
                  autoCorrect={false}
                  keyboardType="url"
                  returnKeyType="next"
                  style={[
                    typography.body,
                    {
                      minHeight: MIN_TOUCH_TARGET,
                      backgroundColor: colors.canvas,
                      color: colors.text,
                      borderWidth: 1,
                      borderColor: colors.border,
                      borderRadius: radius.md,
                      paddingHorizontal: spacing.md,
                    },
                  ]}
                />
              </View>
            ) : (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surfaceMuted,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                }}
              >
                <Icon name="shield" size={16} color={colors.accent} />
                <Text
                  numberOfLines={1}
                  style={[typography.caption, typography.mono, { color: colors.textSecondary, flex: 1 }]}
                >
                  {serverUrl || 'This hub'}
                </Text>
              </View>
            )}

            {joining ? (
              <JoinPanel serverUrl={urlInput} onHoldingToken={setHoldingToken} />
            ) : (
              <>
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                SIGN-IN TOKEN
              </Text>
              <BridgeTextInput
                value={tokenInput}
                onChangeText={setTokenInput}
                placeholder="brg_..."
                accessibilityLabel="Sign-in token"
                placeholderTextColor={colors.textMuted}
                secureTextEntry
                autoCapitalize="none"
                autoCorrect={false}
                returnKeyType="go"
                onSubmitEditing={() => void handleConnect()}
                style={[
                  typography.mono,
                  {
                    minHeight: MIN_TOUCH_TARGET,
                    fontSize: 15,
                    backgroundColor: colors.canvas,
                    color: colors.text,
                    borderWidth: 1,
                    borderColor: colors.border,
                    borderRadius: radius.md,
                    paddingHorizontal: spacing.md,
                  },
                ]}
              />
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                You got this when you joined or set up the hub. Lost it? Ask the person who runs the
                hub for a new one.
              </Text>
            </View>

            {errorText ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm,
                  padding: spacing.md,
                  borderRadius: radius.sm,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <Icon name="alert" size={16} color={colors.danger} />
                <Text selectable style={[typography.subhead, { color: colors.danger, flex: 1 }]}>
                  {errorText}
                </Text>
              </View>
            ) : null}

            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Sign in to Bridge"
              disabled={submitting}
              onPress={() => void handleConnect()}
              style={({ pressed }) => ({
                minHeight: 48,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.accent,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: submitting ? 0.65 : pressed ? 0.85 : 1,
              })}
            >
              {submitting ? (
                <BridgeLoader size="sm" color={colors.onAccent} accessibilityLabel="Signing in" />
              ) : (
                <Text style={[typography.headline, { color: colors.onAccent }]}>
                  Sign in
                </Text>
              )}
            </Pressable>
              </>
            )}

            {holdingToken ? null : (
              <Pressable
                accessibilityRole="button"
                onPress={() => setJoining((value) => !value)}
                style={{
                  minHeight: MIN_TOUCH_TARGET,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                  {joining ? 'I already have a sign-in token' : 'I have an invite'}
                </Text>
              </Pressable>
            )}
          </View>
        </View>
      </ScrollView>
    </KeyboardAvoidingView>
  );
}
