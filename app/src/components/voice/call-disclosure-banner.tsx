import React from 'react';
import { Text, View } from 'react-native';

import { getDisclosureSummary } from '@/lib/voice';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call } from '@/types/bridge';

export function CallDisclosureBanner({
  call,
  mediaAvailable,
}: {
  call: Call;
  mediaAvailable: boolean;
}) {
  const { colors } = useAppTheme();
  const summary = getDisclosureSummary(call, mediaAvailable);

  return (
    <View
      accessibilityRole="summary"
      style={{
        marginHorizontal: spacing.md,
        marginBottom: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: spacing.sm + 1,
        borderRadius: radius.md,
        backgroundColor: colors.surfaceMuted,
        borderWidth: 1,
        borderColor: colors.warningBorder,
        gap: 4,
      }}
    >
      <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
        <Text style={{ color: colors.text, fontWeight: '700' }}>
          {`${summary.headline} `}
        </Text>
        {summary.servicesDetail}
      </Text>
      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
        {summary.safetyNote}
      </Text>
    </View>
  );
}
