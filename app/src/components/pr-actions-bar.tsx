import React, { useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { PrAction, PrMergeMethod, ReviewRecord, WorkItem } from '@/types/bridge';

const MERGE_METHODS: { key: PrMergeMethod; label: string }[] = [
  { key: 'merge', label: 'Merge commit' },
  { key: 'squash', label: 'Squash' },
  { key: 'rebase', label: 'Rebase' },
];

const PASSING_CHECKS = ['green', 'passing', 'passed', 'success'];

/** Anything worth a second look before merging. None of it blocks: that's the person's call. */
function mergeWarnings(item: WorkItem, reviews: ReviewRecord[]): string[] {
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

/**
 * Ready / draft, close and merge for a PR item. The caller decides who sees it (the hub refuses
 * everyone but the owner and project Admins anyway).
 */
export function PrActionsBar({
  item,
  reviews,
  onAction,
}: {
  item: WorkItem;
  reviews: ReviewRecord[];
  onAction: (action: PrAction, mergeMethod?: PrMergeMethod, headSha?: string) => Promise<void>;
}) {
  const { colors } = useAppTheme();
  // A merge confirmation keeps the head it was opened on: the item updates live underneath it.
  const [confirming, setConfirming] = useState<
    { kind: 'close' } | { kind: 'merge'; headSha: string } | null
  >(null);
  const [method, setMethod] = useState<PrMergeMethod>('merge');
  const [busy, setBusy] = useState<PrAction | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = async (action: PrAction) => {
    if (busy) return;
    setBusy(action);
    setError(null);
    try {
      if (action === 'merge') {
        if (confirming?.kind !== 'merge') return;
        await onAction(action, method, confirming.headSha);
      } else {
        await onAction(action);
      }
      setConfirming(null);
    } catch (err) {
      setConfirming(null);
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const button = (
    label: string,
    onPress: () => void,
    tone: 'plain' | 'primary' | 'danger',
    options: { busy?: boolean; disabled?: boolean; selected?: boolean } = {},
  ) => {
    const foreground =
      tone === 'primary' ? colors.onAccent : tone === 'danger' ? colors.danger : colors.text;
    return (
      <Pressable
        key={label}
        accessibilityRole="button"
        accessibilityState={{
          disabled: Boolean(busy) || options.disabled,
          selected: options.selected,
        }}
        disabled={Boolean(busy) || options.disabled}
        onPress={onPress}
        style={({ pressed }) => ({
          minHeight: MIN_TOUCH_TARGET,
          paddingHorizontal: spacing.md,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'center',
          gap: 6,
          borderRadius: radius.sm,
          borderCurve: 'continuous',
          borderWidth: 1,
          backgroundColor:
            tone === 'primary'
              ? colors.accent
              : tone === 'danger'
                ? colors.dangerSoft
                : options.selected
                  ? colors.accentSoft
                  : colors.surface,
          borderColor:
            tone === 'primary'
              ? colors.accent
              : tone === 'danger'
                ? colors.dangerBorder
                : options.selected
                  ? colors.accentBorder
                  : colors.border,
          opacity: pressed || options.disabled || (busy && !options.busy) ? 0.6 : 1,
        })}
      >
        {options.busy ? <BridgeLoader size="xs" color={foreground} accessibilityLabel={label} /> : null}
        <Text style={[typography.caption, { color: foreground, fontWeight: '700' }]}>{label}</Text>
      </Pressable>
    );
  };

  const row = { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs } as const;
  const headSha = item.head_sha;
  const canMerge = !item.is_draft && Boolean(headSha);
  const shortHead = confirming?.kind === 'merge' ? confirming.headSha.slice(0, 8) : '';
  const headMoved = confirming?.kind === 'merge' && confirming.headSha !== headSha;
  if (confirming?.kind === 'merge' && item.is_draft) setConfirming(null);

  return (
    <View style={{ gap: spacing.xs }}>
      {confirming === null ? (
        <View style={row}>
          {item.is_draft
            ? button('Ready for review', () => void run('ready'), 'primary', { busy: busy === 'ready' })
            : null}
          {canMerge && headSha
            ? button('Merge…', () => setConfirming({ kind: 'merge', headSha }), 'primary')
            : null}
          {!item.is_draft
            ? button('Convert to draft', () => void run('draft'), 'plain', { busy: busy === 'draft' })
            : null}
          {button('Close PR…', () => setConfirming({ kind: 'close' }), 'danger')}
        </View>
      ) : null}

      {confirming?.kind === 'close' ? (
        <View style={{ gap: spacing.xs }}>
          <Text style={[typography.caption, { color: colors.text }]}>
            {`Close PR #${item.pr_number} without merging it? Its branch is kept.`}
          </Text>
          <View style={row}>
            {button('Close PR', () => void run('close'), 'danger', { busy: busy === 'close' })}
            {button('Cancel', () => setConfirming(null), 'plain')}
          </View>
        </View>
      ) : null}

      {confirming?.kind === 'merge' ? (
        <View style={{ gap: spacing.xs }}>
          <Text style={[typography.caption, { color: colors.text }]}>
            {`Merge PR #${item.pr_number} at ${shortHead}?`}
          </Text>
          {(headMoved
            ? ['New commits arrived. Cancel and review them before merging.']
            : mergeWarnings(item, reviews)
          ).map((warning) => (
            <View key={warning} style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Icon name="alert" size={13} color={colors.warning} />
              <Text numberOfLines={2} style={[typography.caption, { color: colors.warning, flexShrink: 1 }]}>
                {warning}
              </Text>
            </View>
          ))}
          <View style={row}>
            {MERGE_METHODS.map((m) =>
              button(m.label, () => setMethod(m.key), 'plain', { selected: method === m.key }),
            )}
          </View>
          <View style={row}>
            {button(`Merge ${shortHead}`, () => void run('merge'), 'primary', {
              busy: busy === 'merge',
              disabled: headMoved,
            })}
            {button('Cancel', () => setConfirming(null), 'plain')}
          </View>
        </View>
      ) : null}

      {error ? (
        <Text accessibilityRole="alert" selectable style={[typography.caption, { color: colors.danger }]}>
          {error}
        </Text>
      ) : null}
    </View>
  );
}
