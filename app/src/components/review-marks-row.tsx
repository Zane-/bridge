import React from 'react';
import { Text, View } from 'react-native';

import { spacing, typography, useAppTheme } from '@/theme';
import type { MarkState, ReviewMark, ReviewMarks } from '@/types/bridge';

import { Icon, type IconName } from './icon';

function markIcon(state: MarkState): IconName {
  switch (state) {
    case 'approved':
      return 'check-circle';
    case 'changes_requested':
    case 'failed':
      return 'x-circle';
    case 'running':
    case 'waiting':
      return 'clock';
    case 'stale':
      return 'alert';
    case 'commented':
      return 'message';
    case 'author':
      return 'user';
    case 'none':
      return 'clock';
  }
}

function SingleMark({ name, mark }: { name: string; mark: ReviewMark }) {
  const { colors } = useAppTheme();

  const color = mark.stale
    ? colors.textMuted
    : mark.state === 'approved'
      ? colors.success
      : mark.state === 'changes_requested' || mark.state === 'failed'
        ? colors.danger
        : mark.state === 'running' || mark.state === 'waiting'
          ? colors.warning
          : colors.textMuted;

  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        gap: 4,
        flexShrink: 1,
      }}
    >
      <Icon name={markIcon(mark.state)} size={13} color={color} />
      <Text
        numberOfLines={1}
        style={[
          typography.caption,
          {
            color: mark.stale ? colors.textMuted : colors.textSecondary,
            fontWeight: '600',
          },
        ]}
      >
        {name}
        <Text style={{ color, fontWeight: '500' }}>{` · ${mark.label}`}</Text>
      </Text>
    </View>
  );
}

/**
 * Fixed-order 3-mark row: Neon -> Tuppence -> Checks.
 * Always pairs an icon + word (never color alone); verdicts on an older head render muted gray with "Old head".
 */
export function ReviewMarksRow({ marks }: { marks: ReviewMarks }) {
  return (
    <View
      style={{
        flexDirection: 'row',
        flexWrap: 'wrap',
        alignItems: 'center',
        gap: spacing.md,
      }}
    >
      <SingleMark name="Neon" mark={marks.neon} />
      <SingleMark name="Tuppence" mark={marks.tuppence} />
      <SingleMark name="Checks" mark={marks.checks} />
    </View>
  );
}
