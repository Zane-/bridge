import * as Haptics from 'expo-haptics';
import React from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon, type IconName } from '@/components/icon';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { PrAction, PrMergeMethod, ReviewRecord, WorkItem } from '@/types/bridge';

export const MERGE_METHODS: { key: PrMergeMethod; label: string }[] = [
  { key: 'merge', label: 'Merge commit' },
  { key: 'squash', label: 'Squash' },
  { key: 'rebase', label: 'Rebase' },
];

export type PrConfirmState = { kind: 'close' } | { kind: 'merge'; headSha: string } | null;

const PASSING_CHECKS = ['green', 'passing', 'passed', 'success'];

/** Anything worth a second look before merging. None of it blocks: that's the person's call. */
export function mergeWarnings(item: WorkItem, reviews: ReviewRecord[]): string[] {
  const warnings: string[] = [];
  const checks = item.checks_status?.trim();
  if (checks && !PASSING_CHECKS.includes(checks.toLowerCase())) {
    warnings.push(`Checks: ${checks}`);
  }
  if (item.has_conflicts) warnings.push('This PR conflicts with its base branch.');
  // Each reviewer's latest verdict at this head. A comment doesn't take a verdict back.
  const head = item.head_sha?.toLowerCase();
  const verdicts = new Map(
    reviews
      .filter((r) => r.head_sha.toLowerCase() === head && r.verdict !== 'commented')
      .sort((a, b) => Date.parse(a.created_at) - Date.parse(b.created_at))
      .map((r) => [r.reviewer_id.toLowerCase(), r.verdict]),
  );
  const latest = [...verdicts.values()];
  if (latest.includes('changes_requested')) {
    warnings.push('Changes were requested at this commit.');
  } else if (!latest.includes('approved')) {
    warnings.push('No approving review at this commit.');
  }
  return warnings;
}

interface PrMenuRowProps {
  icon: IconName;
  label: string;
  subtitle: string;
  tone: 'default' | 'accent' | 'danger';
  busy?: boolean;
  disabled?: boolean;
  onPress: () => void;
}

function PrMenuRow({
  icon,
  label,
  subtitle,
  tone,
  busy = false,
  disabled = false,
  onPress,
}: PrMenuRowProps) {
  const { colors } = useAppTheme();
  const iconColor =
    tone === 'danger' ? colors.danger : tone === 'accent' ? colors.accent : colors.textSecondary;
  const labelColor =
    tone === 'danger' ? colors.danger : tone === 'accent' ? colors.accent : colors.text;
  const badgeBg =
    tone === 'danger'
      ? colors.dangerSoft
      : tone === 'accent'
        ? colors.accentSoft
        : colors.surfaceMuted;

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityState={{ disabled: busy || disabled }}
      disabled={busy || disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: 11,
        minHeight: MIN_TOUCH_TARGET,
        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
        opacity: disabled && !busy ? 0.55 : 1,
      })}
    >
      <View
        style={{
          width: 28,
          height: 28,
          borderRadius: radius.sm,
          backgroundColor: badgeBg,
          alignItems: 'center',
          justifyContent: 'center',
        }}
      >
        {busy ? (
          <BridgeLoader size="xs" color={iconColor} accessibilityLabel={label} />
        ) : (
          <Icon name={icon} size={15} color={iconColor} />
        )}
      </View>
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text numberOfLines={1} style={[typography.subhead, { color: labelColor, fontWeight: '600' }]}>
          {label}
        </Text>
        <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
          {subtitle}
        </Text>
      </View>
    </Pressable>
  );
}

export function PrMenuActionRows({
  item,
  busy,
  onStartConfirm,
  onRunImmediate,
}: {
  item: WorkItem;
  busy: PrAction | null;
  onStartConfirm: (next: Exclude<PrConfirmState, null>) => void;
  onRunImmediate: (action: 'ready' | 'draft') => void;
}) {
  const { colors } = useAppTheme();
  const headSha = item.head_sha;
  const canMerge = !item.is_draft && Boolean(headSha);
  const anyBusy = Boolean(busy);

  return (
    <>
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          paddingHorizontal: spacing.md,
          paddingTop: 6,
          paddingBottom: 2,
        }}
      >
        <Text
          style={[
            typography.caption,
            {
              color: colors.textMuted,
              fontWeight: '700',
              letterSpacing: 0.6,
              fontSize: 11,
            },
          ]}
        >
          {`GITHUB PR${item.pr_number ? ` #${item.pr_number}` : ''}`}
        </Text>
        {busy ? <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Updating PR" /> : null}
      </View>

      {item.is_draft ? (
        <PrMenuRow
          icon="check-circle"
          label={busy === 'ready' ? 'Marking ready…' : 'Ready for review'}
          subtitle="Mark PR ready for review & merge"
          tone="accent"
          busy={busy === 'ready'}
          disabled={anyBusy}
          onPress={() => {
            if (Platform.OS === 'ios') void Haptics.selectionAsync();
            onRunImmediate('ready');
          }}
        />
      ) : null}

      {canMerge && headSha ? (
        <PrMenuRow
          icon="code-branch"
          label="Merge PR…"
          subtitle={`Commit ${headSha.slice(0, 8)}`}
          tone="accent"
          disabled={anyBusy}
          onPress={() => {
            if (Platform.OS === 'ios') void Haptics.selectionAsync();
            onStartConfirm({ kind: 'merge', headSha });
          }}
        />
      ) : null}

      {!item.is_draft ? (
        <PrMenuRow
          icon="file"
          label={busy === 'draft' ? 'Converting to draft…' : 'Convert to draft'}
          subtitle="Move PR back to draft state"
          tone="default"
          busy={busy === 'draft'}
          disabled={anyBusy}
          onPress={() => {
            if (Platform.OS === 'ios') void Haptics.selectionAsync();
            onRunImmediate('draft');
          }}
        />
      ) : null}

      <PrMenuRow
        icon="x-circle"
        label="Close PR…"
        subtitle="Close without merging"
        tone="danger"
        disabled={anyBusy}
        onPress={() => {
          if (Platform.OS === 'ios') void Haptics.selectionAsync();
          onStartConfirm({ kind: 'close' });
        }}
      />
    </>
  );
}

export function PrActionConfirmPanel({
  item,
  reviews,
  confirming,
  method,
  onChangeMethod,
  busy,
  error,
  onConfirm,
  onCancel,
}: {
  item: WorkItem;
  reviews: ReviewRecord[];
  confirming: Exclude<PrConfirmState, null>;
  method: PrMergeMethod;
  onChangeMethod: (next: PrMergeMethod) => void;
  busy: PrAction | null;
  error: string | null;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const { colors } = useAppTheme();
  const anyBusy = Boolean(busy);

  if (confirming.kind === 'close') {
    const closing = busy === 'close';
    return (
      <View style={{ gap: spacing.sm }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
          <View
            style={{
              width: 30,
              height: 30,
              borderRadius: radius.sm,
              backgroundColor: colors.dangerSoft,
              alignItems: 'center',
              justifyContent: 'center',
            }}
          >
            <Icon name="x-circle" size={15} color={colors.danger} />
          </View>
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text style={[typography.headline, { color: colors.text }]}>
              {`Close PR #${item.pr_number}?`}
            </Text>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
              {item.title}
            </Text>
          </View>
        </View>
        <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
          {`Close PR #${item.pr_number} without merging it? Its branch is kept.`}
        </Text>
        {error ? (
          <Text accessibilityRole="alert" selectable style={[typography.caption, { color: colors.danger }]}>
            {error}
          </Text>
        ) : null}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'flex-end',
            flexWrap: 'wrap',
            gap: spacing.xs,
            marginTop: 2,
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Cancel close PR"
            disabled={anyBusy}
            onPress={onCancel}
            style={({ pressed }) => ({
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: pressed ? colors.surfaceRaised : colors.surfaceMuted,
              borderWidth: 1,
              borderColor: colors.border,
              alignItems: 'center',
              justifyContent: 'center',
              opacity: anyBusy ? 0.5 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              Cancel
            </Text>
          </Pressable>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Confirm close PR"
            disabled={anyBusy}
            onPress={() => {
              if (Platform.OS === 'ios') {
                void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Warning);
              }
              onConfirm();
            }}
            style={({ pressed }) => ({
              minHeight: 36,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: colors.danger,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 6,
              opacity: pressed || anyBusy ? 0.78 : 1,
            })}
          >
            {closing ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Closing PR" />
            ) : (
              <Icon name="x-circle" size={13} color={colors.onAccent} />
            )}
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              {closing ? 'Closing…' : 'Close PR'}
            </Text>
          </Pressable>
        </View>
      </View>
    );
  }

  const merging = busy === 'merge';
  const shortHead = confirming.headSha.slice(0, 8);
  const headMoved = confirming.headSha !== item.head_sha;
  const warnings = headMoved
    ? ['New commits arrived. Cancel and review them before merging.']
    : mergeWarnings(item, reviews);

  return (
    <View style={{ gap: spacing.sm }}>
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
        <View
          style={{
            width: 30,
            height: 30,
            borderRadius: radius.sm,
            backgroundColor: colors.accentSoft,
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          <Icon name="code-branch" size={15} color={colors.accent} />
        </View>
        <View style={{ flex: 1, minWidth: 0 }}>
          <Text style={[typography.headline, { color: colors.text }]}>
            {`Merge PR #${item.pr_number}?`}
          </Text>
          <Text numberOfLines={1} style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
            {`Commit ${shortHead}`}
          </Text>
        </View>
      </View>

      {warnings.length > 0 ? (
        <View style={{ gap: 4 }}>
          {warnings.map((warning) => (
            <View key={warning} style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Icon name="alert" size={13} color={colors.warning} />
              <Text
                numberOfLines={2}
                style={[typography.caption, { color: colors.warning, flexShrink: 1, lineHeight: 16 }]}
              >
                {warning}
              </Text>
            </View>
          ))}
        </View>
      ) : null}

      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
        {MERGE_METHODS.map((m) => {
          const selected = method === m.key;
          return (
            <Pressable
              key={m.key}
              accessibilityRole="button"
              accessibilityState={{ selected, disabled: anyBusy }}
              disabled={anyBusy}
              onPress={() => {
                if (Platform.OS === 'ios') void Haptics.selectionAsync();
                onChangeMethod(m.key);
              }}
              style={({ pressed }) => ({
                minHeight: 34,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                borderWidth: 1,
                alignItems: 'center',
                justifyContent: 'center',
                backgroundColor: selected ? colors.accentSoft : colors.surfaceMuted,
                borderColor: selected ? colors.accentBorder : colors.border,
                opacity: pressed || anyBusy ? 0.7 : 1,
              })}
            >
              <Text
                style={[
                  typography.caption,
                  {
                    color: selected ? colors.accent : colors.textSecondary,
                    fontWeight: selected ? '700' : '600',
                  },
                ]}
              >
                {m.label}
              </Text>
            </Pressable>
          );
        })}
      </View>

      {error ? (
        <Text accessibilityRole="alert" selectable style={[typography.caption, { color: colors.danger }]}>
          {error}
        </Text>
      ) : null}

      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'flex-end',
          flexWrap: 'wrap',
          gap: spacing.xs,
          marginTop: 2,
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Cancel merge PR"
          disabled={anyBusy}
          onPress={onCancel}
          style={({ pressed }) => ({
            minHeight: 36,
            paddingHorizontal: spacing.md,
            borderRadius: radius.sm,
            borderCurve: 'continuous',
            backgroundColor: pressed ? colors.surfaceRaised : colors.surfaceMuted,
            borderWidth: 1,
            borderColor: colors.border,
            alignItems: 'center',
            justifyContent: 'center',
            opacity: anyBusy ? 0.5 : 1,
          })}
        >
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            Cancel
          </Text>
        </Pressable>
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Confirm merge PR"
          disabled={anyBusy || headMoved}
          onPress={() => {
            if (Platform.OS === 'ios') {
              void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium);
            }
            onConfirm();
          }}
          style={({ pressed }) => ({
            minHeight: 36,
            paddingHorizontal: spacing.md,
            borderRadius: radius.sm,
            borderCurve: 'continuous',
            backgroundColor: colors.accent,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 6,
            opacity: pressed || anyBusy || headMoved ? 0.6 : 1,
          })}
        >
          {merging ? (
            <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Merging PR" />
          ) : (
            <Icon name="code-branch" size={13} color={colors.onAccent} />
          )}
          <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
            {merging ? 'Merging…' : `Merge ${shortHead}`}
          </Text>
        </Pressable>
      </View>
    </View>
  );
}
