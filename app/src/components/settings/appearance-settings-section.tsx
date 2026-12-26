import React from 'react';
import { Pressable, Switch, Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';

import { SettingsSectionCard } from './settings-primitives';

export function AppearanceSettingsSection() {
  const { colors, mode, toggleMode } = useAppTheme();

  return (
    <View style={{ gap: spacing.md }}>
      <SettingsSectionCard>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.md,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1 }}>
            <Icon name={mode === 'dark' ? 'moon' : 'sun'} size={18} color={colors.accent} />
            <View style={{ flex: 1 }}>
              <Text style={[typography.headline, { color: colors.text }]}>Dark Mode</Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {mode === 'dark' ? 'Obsidian starship palette' : 'Crisp light surface'}
              </Text>
            </View>
          </View>
          <Switch value={mode === 'dark'} onValueChange={toggleMode} />
        </View>

        <View style={{ flexDirection: 'row', gap: spacing.sm }}>
          {(
            [
              {
                id: 'dark',
                label: 'Obsidian Dark',
                bg: '#0b0f19',
                card: '#131926',
                accent: '#38bdf8',
                text: '#f1f5f9',
              },
              {
                id: 'light',
                label: 'Crisp Light',
                bg: '#f8fafc',
                card: '#ffffff',
                accent: '#0284c7',
                text: '#0f172a',
              },
            ] as const
          ).map((swatch) => {
            const active = mode === swatch.id;
            return (
              <Pressable
                key={swatch.id}
                accessibilityRole="radio"
                accessibilityState={{ selected: active }}
                onPress={() => {
                  if (!active) toggleMode();
                }}
                style={{
                  flex: 1,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: swatch.bg,
                  borderWidth: 2,
                  borderColor: active ? colors.accent : colors.border,
                  gap: spacing.xs,
                }}
              >
                <View
                  style={{
                    height: 22,
                    borderRadius: radius.sm,
                    backgroundColor: swatch.card,
                    flexDirection: 'row',
                    alignItems: 'center',
                    paddingHorizontal: 6,
                    gap: 4,
                  }}
                >
                  <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: swatch.accent }} />
                  <View style={{ flex: 1, height: 4, borderRadius: 2, backgroundColor: swatch.text, opacity: 0.25 }} />
                </View>
                <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
                  <Text style={[typography.caption, { color: swatch.text, fontWeight: '600' }]}>
                    {swatch.label}
                  </Text>
                  {active ? <Icon name="check-circle" size={14} color={swatch.accent} /> : null}
                </View>
              </Pressable>
            );
          })}
        </View>
      </SettingsSectionCard>
    </View>
  );
}
