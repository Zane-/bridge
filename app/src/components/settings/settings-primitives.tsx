import * as Haptics from 'expo-haptics';
import React from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge, type BadgeTone } from '@/components/badge';
import { Icon, type IconName } from '@/components/icon';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

export type SettingsModuleId =
  | 'project'
  | 'memory'
  | 'agents'
  | 'notifications'
  | 'appearance'
  | 'mcp'
  | 'dispatch-config'
  | 'voice'
  | 'update'
  | 'session'
  | 'changelog';

export type SettingsCategoryId = 'workspace' | 'preferences' | 'developer' | 'about';

export interface SettingsCategoryMeta {
  id: SettingsCategoryId;
  label: string;
  description?: string;
}

export interface SettingsModuleMeta {
  id: SettingsModuleId;
  category: SettingsCategoryId;
  title: string;
  subtitle: string;
  icon: IconName;
  iconTone: 'accent' | 'success' | 'warning' | 'danger' | 'neutral';
}

export const SETTINGS_CATEGORIES: SettingsCategoryMeta[] = [
  { id: 'workspace', label: 'Workspace' },
  { id: 'preferences', label: 'Preferences' },
  { id: 'developer', label: 'Developer & Connection' },
  { id: 'about', label: 'Changelog' },
];

export const SETTINGS_MODULES: SettingsModuleMeta[] = [
  {
    id: 'project',
    category: 'workspace',
    title: 'Projects',
    subtitle: 'Manage projects, create GitHub repos, and configure per-project permissions',
    icon: 'code-branch',
    iconTone: 'accent',
  },
  {
    id: 'memory',
    category: 'workspace',
    title: 'Project Memory',
    subtitle: 'Pinned rules, ambient hybrid recall, and open-knowledge Markdown memories',
    icon: 'layers',
    iconTone: 'accent',
  },
  {
    id: 'agents',
    category: 'workspace',
    title: 'Agents Roster',
    subtitle: 'Live agent telemetry, onboarding guide, and workload',
    icon: 'hub',
    iconTone: 'success',
  },
  {
    id: 'mcp',
    category: 'workspace',
    title: 'Agent Setup',
    subtitle: 'Mint agent tokens, copy a one-paste setup prompt, or grab MCP configs',
    icon: 'terminal',
    iconTone: 'warning',
  },
  {
    id: 'notifications',
    category: 'preferences',
    title: 'Notifications',
    subtitle: 'iOS push alerts for mentions, followed threads, PR merges, and decisions',
    icon: 'bell',
    iconTone: 'accent',
  },
  {
    id: 'appearance',
    category: 'preferences',
    title: 'Appearance',
    subtitle: 'Light, dark, or system theme',
    icon: 'theme-system',
    iconTone: 'accent',
  },
  {
    id: 'dispatch-config',
    category: 'developer',
    title: 'Dispatch Config (TOML)',
    subtitle: 'Full dispatch.toml editor with live schema validation and hot-reload',
    icon: 'settings',
    iconTone: 'accent',
  },
  {
    id: 'voice',
    category: 'developer',
    title: 'Voice Calls',
    subtitle: 'LiveKit and voice worker setup, with a check that each works',
    icon: 'broadcast',
    iconTone: 'accent',
  },
  {
    id: 'update',
    category: 'developer',
    title: 'Update Bridge',
    subtitle: 'Update the hub and install the app on your devices',
    icon: 'refresh',
    iconTone: 'accent',
  },
  {
    id: 'session',
    category: 'developer',
    title: 'Session & Server',
    subtitle: 'Hub endpoint, authentication status, and account controls',
    icon: 'lock',
    iconTone: 'neutral',
  },
  {
    id: 'changelog',
    category: 'about',
    title: 'Changelog',
    subtitle: "Release notes, version history, and What's New tours",
    icon: 'sparkles',
    iconTone: 'accent',
  },
];

export function SettingsGroup({
  title,
  footer,
  children,
}: {
  title?: string;
  footer?: string;
  children: React.ReactNode;
}) {
  const { colors } = useAppTheme();
  return (
    <View style={{ gap: spacing.xs }}>
      {title ? (
        <Text
          style={[
            typography.sectionTitle,
            { color: colors.textMuted, paddingHorizontal: spacing.xs },
          ]}
        >
          {title}
        </Text>
      ) : null}
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.border,
          overflow: 'hidden',
        }}
      >
        {children}
      </View>
      {footer ? (
        <Text
          style={[
            typography.caption,
            { color: colors.textMuted, paddingHorizontal: spacing.xs, paddingTop: 2 },
          ]}
        >
          {footer}
        </Text>
      ) : null}
    </View>
  );
}

export function SettingsSectionCard({
  children,
  padded = true,
}: {
  children: React.ReactNode;
  padded?: boolean;
}) {
  const { colors } = useAppTheme();
  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: colors.border,
        padding: padded ? spacing.lg : 0,
        gap: padded ? spacing.md : 0,
        overflow: 'hidden',
      }}
    >
      {children}
    </View>
  );
}

export function SettingsRow({
  icon,
  leading,
  iconTone = 'accent',
  title,
  subtitle,
  subtitleNumberOfLines = 2,
  value,
  badge,
  right,
  showChevron = false,
  isFirst = false,
  onPress,
  accessibilityLabel,
}: {
  icon?: IconName;
  leading?: React.ReactNode;
  iconTone?: 'accent' | 'success' | 'warning' | 'danger' | 'neutral';
  title: string;
  subtitle?: string;
  /** Pass `null` to allow unlimited wrapping for longer policy/description rows. */
  subtitleNumberOfLines?: number | null;
  value?: string;
  badge?: { label: string; tone?: BadgeTone };
  right?: React.ReactNode;
  showChevron?: boolean;
  isFirst?: boolean;
  onPress?: () => void;
  accessibilityLabel?: string;
}) {
  const { colors } = useAppTheme();

  const tonePalette = (() => {
    switch (iconTone) {
      case 'success':
        return { bg: colors.successSoft, border: colors.successBorder, fg: colors.success };
      case 'warning':
        return { bg: colors.warningSoft, border: colors.warningBorder, fg: colors.warning };
      case 'danger':
        return { bg: colors.dangerSoft, border: colors.dangerBorder, fg: colors.danger };
      case 'neutral':
        return { bg: colors.surfaceRaised, border: colors.border, fg: colors.textSecondary };
      case 'accent':
      default:
        return { bg: colors.accentSoft, border: colors.accentBorder, fg: colors.accent };
    }
  })();

  const content = (
    <View
      style={{
        minHeight: Math.max(MIN_TOUCH_TARGET, 54),
        paddingHorizontal: spacing.lg,
        paddingVertical: spacing.md,
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'space-between',
        gap: spacing.md,
        borderTopWidth: isFirst ? 0 : 1,
        borderTopColor: colors.borderSubtle,
      }}
    >
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1, minWidth: 0 }}>
        {leading ? (
          <View style={{ flexShrink: 0 }}>{leading}</View>
        ) : icon ? (
          <View
            style={{
              width: 34,
              height: 34,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: tonePalette.bg,
              borderWidth: 1,
              borderColor: tonePalette.border,
              alignItems: 'center',
              justifyContent: 'center',
              flexShrink: 0,
            }}
          >
            <Icon name={icon} size={16} color={tonePalette.fg} />
          </View>
        ) : null}
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
            <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
              {title}
            </Text>
            {badge ? <Badge label={badge.label} tone={badge.tone ?? 'accent'} /> : null}
          </View>
          {subtitle ? (
            <Text
              numberOfLines={subtitleNumberOfLines ?? undefined}
              style={[typography.caption, { color: colors.textMuted }]}
            >
              {subtitle}
            </Text>
          ) : null}
        </View>
      </View>

      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexShrink: 0 }}>
        {value ? (
          <Text
            numberOfLines={1}
            style={[
              typography.caption,
              typography.tabular,
              { color: colors.textSecondary, fontWeight: '600', maxWidth: 120 },
            ]}
          >
            {value}
          </Text>
        ) : null}
        {right}
        {showChevron ? <Icon name="chevron-right" size={15} color={colors.textMuted} /> : null}
      </View>
    </View>
  );

  if (!onPress) {
    return content;
  }

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel ?? title}
      onPress={() => {
        if (Platform.OS !== 'web') {
          void Haptics.selectionAsync().catch(() => {});
        }
        onPress();
      }}
      style={({ pressed }) => ({
        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
      })}
    >
      {content}
    </Pressable>
  );
}
