import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { Icon, type IconName } from '@/components/icon';
import {
  bpsToSimilarity,
  formatSkillActivationMeta,
  formatSkillSourceMeta,
  normalizeSkillActivation,
  summarizeSkillTriggers,
} from '@/lib/skill-triggers';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ProjectSkill, SkillActivationMode, SkillSource } from '@/types/bridge';

/** Selectable pill used for filters, turn modes, and segmented pickers on the Skills screen. */
export function SkillChoicePill({
  label,
  selected,
  disabled,
  onPress,
  accessibilityLabel,
  count,
}: {
  label: string;
  selected: boolean;
  disabled?: boolean;
  onPress: () => void;
  accessibilityLabel?: string;
  count?: number;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel ?? label}
      accessibilityState={{ selected, disabled: Boolean(disabled) }}
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: 5,
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: 6,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: selected ? colors.accentBorder : colors.border,
        backgroundColor: selected
          ? colors.accentSoft
          : pressed
            ? colors.surfaceRaised
            : colors.canvas,
        opacity: disabled ? 0.5 : 1,
      })}
    >
      <Text
        style={[
          typography.caption,
          {
            color: selected ? colors.accent : colors.textSecondary,
            fontWeight: selected ? '700' : '500',
          },
        ]}
      >
        {label}
      </Text>
      {count !== undefined ? (
        <Text
          style={[
            typography.caption,
            typography.tabular,
            { color: selected ? colors.accent : colors.textMuted, fontSize: 11 },
          ]}
        >
          {count}
        </Text>
      ) : null}
    </Pressable>
  );
}

export function SkillSourceBadge({ source }: { source: SkillSource }) {
  const meta = formatSkillSourceMeta(source);
  return <Badge label={meta.label} tone={meta.tone} icon={meta.icon as IconName} />;
}

export function SkillActivationBadge({ mode }: { mode: SkillActivationMode }) {
  const meta = formatSkillActivationMeta(mode);
  return <Badge label={meta.label} tone={meta.tone} icon={meta.icon as IconName} />;
}

/** Compact trigger summary chips (paths / keywords / errors / semantic) with preview values. */
export function SkillTriggerChips({ skill }: { skill: ProjectSkill }) {
  const { colors } = useAppTheme();
  const activation = normalizeSkillActivation(skill.activation);
  const summary = summarizeSkillTriggers(skill.triggers);
  if (activation.mode !== 'triggered' && !summary.hasAny) return null;
  return (
    <View style={{ gap: 4 }}>
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
        {summary.chips.map((chip) => (
          <Badge
            key={chip.kind}
            label={chip.shortLabel}
            tone="neutral"
            icon={chip.icon as IconName}
          />
        ))}
        {activation.mode === 'triggered' ? (
          <>
            <Badge
              label={`≥ ${bpsToSimilarity(activation.min_similarity_bps).toFixed(2)} sim`}
              tone="muted"
              mono
            />
            <Badge label={`P${activation.priority}`} tone="muted" mono />
          </>
        ) : null}
        {activation.mode === 'triggered' && !summary.hasAny ? (
          <Badge label="No triggers" tone="danger" icon="alert" />
        ) : null}
      </View>
      {summary.chips.some((c) => c.preview.length > 0) ? (
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 4 }}>
          {summary.chips.flatMap((chip) => [
            ...chip.preview.map((value) => (
              <View
                key={`${chip.kind}:${value}`}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 3,
                  maxWidth: '100%',
                  flexShrink: 1,
                  paddingHorizontal: 6,
                  paddingVertical: 2,
                  borderRadius: radius.sm,
                  backgroundColor: colors.codeBg,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                }}
              >
                <Icon name={chip.icon as IconName} size={10} color={colors.textMuted} />
                <Text
                  numberOfLines={1}
                  style={[typography.mono, { color: colors.textSecondary, fontSize: 11, flexShrink: 1 }]}
                >
                  {value}
                </Text>
              </View>
            )),
            ...(chip.overflow > 0
              ? [
                  <Text
                    key={`${chip.kind}:more`}
                    style={[typography.caption, { color: colors.textMuted, fontSize: 11, alignSelf: 'center' }]}
                  >
                    {`+${chip.overflow}`}
                  </Text>,
                ]
              : []),
          ])}
        </View>
      ) : null}
    </View>
  );
}

/** Small bordered header/card action button. */
export function SkillActionButton({
  label,
  icon,
  onPress,
  disabled,
  tone = 'neutral',
  loading,
  accessibilityLabel,
}: {
  label: string;
  icon?: IconName;
  onPress: () => void;
  disabled?: boolean;
  tone?: 'neutral' | 'accent' | 'primary' | 'danger';
  loading?: React.ReactNode;
  accessibilityLabel?: string;
}) {
  const { colors } = useAppTheme();
  const palette = {
    neutral: { border: colors.border, bg: colors.surface, fg: colors.textSecondary },
    accent: { border: colors.accentBorder, bg: colors.accentSoft, fg: colors.accent },
    primary: { border: colors.accent, bg: colors.accent, fg: colors.onAccent },
    danger: { border: colors.dangerBorder, bg: colors.dangerSoft, fg: colors.danger },
  }[tone];
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel ?? label}
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        minHeight: 36,
        paddingHorizontal: spacing.sm + 2,
        borderRadius: radius.sm,
        flexDirection: 'row',
        alignItems: 'center',
        gap: 5,
        borderWidth: 1,
        borderColor: palette.border,
        backgroundColor: palette.bg,
        opacity: disabled ? 0.5 : pressed ? 0.8 : 1,
      })}
    >
      {loading ?? (icon ? <Icon name={icon} size={14} color={palette.fg} /> : null)}
      <Text style={[typography.caption, { color: palette.fg, fontWeight: tone === 'primary' ? '700' : '600' }]}>
        {label}
      </Text>
    </Pressable>
  );
}
