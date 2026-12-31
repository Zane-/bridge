import React, { useMemo } from 'react';
import { Text, View } from 'react-native';

import { classifyModel, shortSha } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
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

function formatMarkDetail(mark: ReviewMark): string {
  if (mark.stale && mark.reviewed_sha) {
    return `${mark.label} (${shortSha(mark.reviewed_sha, 7)})`;
  }
  if (mark.state === 'changes_requested' && (mark.findings_count ?? 0) > 0) {
    return `${mark.label} (${mark.findings_count})`;
  }
  return mark.label;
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
        <Text style={{ color, fontWeight: '500' }}>{` · ${formatMarkDetail(mark)}`}</Text>
      </Text>
    </View>
  );
}

/**
 * Fixed-order 3-mark row: Peer reviewer A (Gemini family) -> Peer reviewer B (Claude family) -> Checks.
 * Resolves labels dynamically from connected agent display names so every workspace shows its own team.
 * Always pairs an icon + word (never color alone); verdicts on an older head render muted gray
 * with the exact prior reviewed SHA, and changes-requested marks include finding counts.
 */
export function ReviewMarksRow({ marks }: { marks: ReviewMarks }) {
  const { agents } = useBridgeStore();
  const { geminiName, claudeName } = useMemo(() => {
    const geminiAgent = agents.find(
      (a) => classifyModel(a.model, a.agent_id).family === 'gemini',
    );
    const claudeAgent = agents.find(
      (a) => classifyModel(a.model, a.agent_id).family === 'claude',
    );
    return {
      geminiName: geminiAgent?.display_name?.trim() || 'Gemini',
      claudeName: claudeAgent?.display_name?.trim() || 'Claude',
    };
  }, [agents]);

  return (
    <View
      style={{
        flexDirection: 'row',
        flexWrap: 'wrap',
        alignItems: 'center',
        gap: spacing.md,
      }}
    >
      <SingleMark name={geminiName} mark={marks.gemini} />
      <SingleMark name={claudeName} mark={marks.claude} />
      <SingleMark name="Checks" mark={marks.checks} />
    </View>
  );
}
