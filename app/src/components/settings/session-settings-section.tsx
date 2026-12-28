import React from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

import { MyAgentsCard } from './my-agents-card';
import { SettingsSectionCard } from './settings-primitives';
import { TokensSettingsCard } from './tokens-settings-card';
import { WorkGrantsCard } from './work-grants-card';

export function SessionSettingsSection({
  onSignedOut,
  onOpenAgentSetup,
}: {
  onSignedOut: () => void;
  onOpenAgentSetup?: () => void;
}) {
  const { colors } = useAppTheme();
  const { caller, devNoAuth, serverUrl, connectionState, signOut, copyText } = useBridgeStore();

  const endpoint = serverUrl || 'Same-origin';

  return (
    <View style={{ gap: spacing.md }}>
      <SettingsSectionCard>
        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textMuted }]}>HUB URL</Text>
          <Pressable
            accessibilityRole="button"
            onPress={() => void copyText(endpoint, 'Copied Hub URL')}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm,
              borderRadius: radius.sm,
              backgroundColor: colors.codeBg,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              opacity: pressed ? 0.8 : 1,
            })}
          >
            <Text selectable numberOfLines={1} style={[typography.mono, { color: colors.text, flex: 1 }]}>
              {endpoint}
            </Text>
            <Icon name="copy" size={14} color={colors.textMuted} />
          </Pressable>
        </View>

        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
          }}
        >
          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted }]}>SIGNED IN AS</Text>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Text style={[typography.headline, { color: colors.text }]}>
                {caller?.display_name || caller?.agent_id || 'Unknown'}
              </Text>
              {caller?.role ? (
                <Badge
                  label={caller.role === 'admin' ? 'admin' : 'human'}
                  tone="accent"
                  icon="shield"
                />
              ) : null}
            </View>
          </View>

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
            <Badge
              label={connectionState === 'live' ? 'Stream Live' : connectionState}
              tone={connectionState === 'live' ? 'success' : 'warning'}
            />
            <Badge
              label={
                devNoAuth
                  ? 'Dev No-Auth'
                  : Platform.OS === 'web'
                    ? 'HttpOnly Cookie'
                    : 'SecureStore Token'
              }
              tone="success"
              icon="lock"
            />
          </View>
        </View>

        {!devNoAuth ? (
          <Pressable
            accessibilityRole="button"
            onPress={() => {
              onSignedOut();
              void signOut();
            }}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: spacing.sm,
              minHeight: MIN_TOUCH_TARGET,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Icon name="logout" size={16} color={colors.danger} />
            <Text style={[typography.headline, { color: colors.danger }]}>Sign Out</Text>
          </Pressable>
        ) : null}
      </SettingsSectionCard>

      {caller?.role === 'admin' ? (
        <TokensSettingsCard />
      ) : (
        <>
          {onOpenAgentSetup ? (
            <SettingsSectionCard>
              <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.md }}>
                <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                  <Text style={[typography.headline, { color: colors.text }]}>My Agents</Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Mint agent tokens, copy the one-paste setup prompt, or revoke agents in Agent Setup.
                  </Text>
                </View>
                <Pressable
                  accessibilityRole="button"
                  onPress={onOpenAgentSetup}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 4,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.xs + 2,
                    borderRadius: radius.full,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    opacity: pressed ? 0.8 : 1,
                    flexShrink: 0,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                    Agent Setup
                  </Text>
                  <Icon name="chevron-right" size={13} color={colors.accent} />
                </Pressable>
              </View>
            </SettingsSectionCard>
          ) : (
            <MyAgentsCard />
          )}
          <WorkGrantsCard />
        </>
      )}
    </View>
  );
}
