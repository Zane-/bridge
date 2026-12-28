import * as Haptics from 'expo-haptics';
import React from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Icon, type IconName } from '@/components/icon';
import { radius, spacing, typography, useAppTheme, type ThemePreference } from '@/theme';

import { SettingsSectionCard } from './settings-primitives';

const THEME_OPTIONS: { id: ThemePreference; label: string; icon: IconName }[] = [
  { id: 'light', label: 'Light', icon: 'sun' },
  { id: 'dark', label: 'Dark', icon: 'moon' },
  { id: 'system', label: 'System', icon: 'theme-system' },
];

export function ThemeSegmentedControl() {
  const { colors, preference, setPreference } = useAppTheme();

  return (
    <View
      accessibilityRole="radiogroup"
      accessibilityLabel="Theme"
      style={{
        flexDirection: 'row',
        backgroundColor: colors.canvas,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        padding: 3,
        gap: 3,
        borderWidth: 1,
        borderColor: colors.border,
      }}
    >
      {THEME_OPTIONS.map((option) => {
        const active = preference === option.id;
        return (
          <Pressable
            key={option.id}
            accessibilityRole="radio"
            accessibilityState={{ selected: active }}
            onPress={() => {
              if (active) return;
              if (Platform.OS !== 'web') {
                void Haptics.selectionAsync().catch(() => {});
              }
              setPreference(option.id);
            }}
            style={({ pressed }) => ({
              flex: 1,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 6,
              minHeight: 36,
              paddingHorizontal: spacing.sm,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: active ? colors.accentSoft : 'transparent',
              borderWidth: 1,
              borderColor: active ? colors.accentBorder : 'transparent',
              opacity: pressed && !active ? 0.72 : 1,
            })}
          >
            <Icon
              name={option.icon}
              size={14}
              color={active ? colors.accent : colors.textSecondary}
              filled={active}
            />
            <Text
              numberOfLines={1}
              style={[
                typography.caption,
                {
                  color: active ? colors.accent : colors.textSecondary,
                  fontWeight: active ? '700' : '600',
                },
              ]}
            >
              {option.label}
            </Text>
          </Pressable>
        );
      })}
    </View>
  );
}

export function AppearanceSettingsSection() {
  const { colors } = useAppTheme();

  return (
    <View style={{ gap: spacing.md }}>
      <SettingsSectionCard>
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.headline, { color: colors.text }]}>Theme</Text>
          <ThemeSegmentedControl />
        </View>
      </SettingsSectionCard>
    </View>
  );
}
