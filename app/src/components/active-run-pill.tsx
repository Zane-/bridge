import * as Haptics from 'expo-haptics';
import React from 'react';
import { Platform, Pressable, Text } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { DispatchRun } from '@/types/bridge';

function liveRunStateLabel(run: DispatchRun): string {
  if (run.cancel_requested_at) return 'Cancelling';
  switch (run.state) {
    case 'queued':
      return 'Queued';
    case 'claimed':
      return 'Starting';
    case 'running':
    default:
      return 'Working';
  }
}

/**
 * Interactive live-activity pill shown on task, roadmap, and PR review cards while an
 * agent is actively running on that item. Renders the Matrix Wave `<BridgeLoader />` and
 * opens the live Run Inspector directly on tap.
 */
export function ActiveRunPill({
  run,
  agentLabel,
  onPress,
}: {
  run: DispatchRun;
  agentLabel?: string;
  onPress: (runId: string) => void;
}) {
  const { colors } = useAppTheme();
  const who = agentLabel?.trim() || run.agent_id;
  const status = liveRunStateLabel(run);
  const cancelling = Boolean(run.cancel_requested_at);

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={`Inspect live session: ${who} ${status}`}
      onPress={(e) => {
        e.stopPropagation?.();
        if (Platform.OS !== 'web') {
          void Haptics.selectionAsync();
        }
        onPress(run.id);
      }}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: 6,
        paddingHorizontal: spacing.sm + 1,
        paddingVertical: 4,
        borderRadius: radius.full,
        backgroundColor: cancelling ? colors.warningSoft : colors.accentSoft,
        borderWidth: 1,
        borderColor: cancelling ? colors.warningBorder : colors.accentBorder,
        flexShrink: 1,
        maxWidth: '100%',
        minWidth: 0,
        opacity: pressed ? 0.76 : 1,
      })}
    >
      <BridgeLoader
        size={12}
        tone={cancelling ? 'warning' : 'accent'}
        accessibilityLabel={`${who} ${status}`}
      />
      <Text
        numberOfLines={1}
        style={[
          typography.caption,
          {
            color: cancelling ? colors.warning : colors.accent,
            fontWeight: '700',
            fontSize: 12,
            lineHeight: 16,
            flexShrink: 1,
          },
        ]}
      >
        {`${who} · ${status}`}
      </Text>
      <Icon
        name="chevron-right"
        size={11}
        color={cancelling ? colors.warning : colors.accent}
      />
    </Pressable>
  );
}
