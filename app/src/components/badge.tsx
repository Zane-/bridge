import React from 'react';
import { Text, View, type StyleProp, type ViewStyle } from 'react-native';

import { radius, spacing, typography, useAppTheme } from '@/theme';

import { Icon, type IconName } from './icon';

export type BadgeTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger' | 'muted';

export interface BadgeProps {
  label: string;
  tone?: BadgeTone;
  icon?: IconName;
  mono?: boolean;
  style?: StyleProp<ViewStyle>;
}

export function Badge({ label, tone = 'neutral', icon, mono = false, style }: BadgeProps) {
  const { colors } = useAppTheme();

  const palette = {
    neutral: { bg: colors.neutralSoft, border: colors.neutralBorder, text: colors.textSecondary },
    muted: { bg: colors.surfaceMuted, border: colors.borderSubtle, text: colors.textMuted },
    accent: { bg: colors.accentSoft, border: colors.accentBorder, text: colors.accent },
    success: { bg: colors.successSoft, border: colors.successBorder, text: colors.success },
    warning: { bg: colors.warningSoft, border: colors.warningBorder, text: colors.warning },
    danger: { bg: colors.dangerSoft, border: colors.dangerBorder, text: colors.danger },
  }[tone];

  return (
    <View
      style={[
        {
          flexDirection: 'row',
          alignItems: 'center',
          gap: spacing.xs,
          paddingHorizontal: spacing.sm,
          paddingVertical: 3,
          borderRadius: radius.full,
          backgroundColor: palette.bg,
          borderWidth: 1,
          borderColor: palette.border,
          flexShrink: 1,
          maxWidth: '100%',
          minWidth: 0,
        },
        style,
      ]}
    >
      {icon ? <Icon name={icon} size={12} color={palette.text} /> : null}
      <Text
        numberOfLines={1}
        style={[
          mono ? typography.mono : typography.caption,
          {
            color: palette.text,
            fontSize: 12,
            lineHeight: 16,
            fontWeight: '600',
            flexShrink: 1,
          },
        ]}
      >
        {label}
      </Text>
    </View>
  );
}
