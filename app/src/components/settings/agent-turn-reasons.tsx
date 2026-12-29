import React, { useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import { turnReasonRows, turnReasonSummary } from '@/lib/turn-reasons';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentRunStats } from '@/types/bridge';

/** What started an agent's recent turns, with what each kind cost. */
export function AgentTurnReasons({ stats }: { stats?: AgentRunStats }) {
  const { colors } = useAppTheme();
  const [expanded, setExpanded] = useState(false);
  const rows = turnReasonRows(stats);
  if (!stats || rows.length === 0) return null;

  return (
    <View
      style={{
        marginLeft: 52,
        backgroundColor: colors.surfaceRaised,
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: colors.borderSubtle,
        overflow: 'hidden',
      }}
    >
      <Pressable
        accessibilityRole="button"
        accessibilityState={{ expanded }}
        onPress={() => setExpanded((v) => !v)}
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          paddingHorizontal: spacing.md,
          paddingVertical: spacing.sm,
          gap: spacing.sm,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
            {`What started turns, last ${stats.days} days`}
          </Text>
          <Text
            numberOfLines={1}
            style={[typography.caption, typography.tabular, { color: colors.textMuted }]}
          >
            {turnReasonSummary(stats)}
          </Text>
        </View>
        <Icon name={expanded ? 'chevron-up' : 'chevron-down'} size={16} color={colors.textMuted} />
      </Pressable>

      {expanded ? (
        <View
          style={{
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
            padding: spacing.md,
            gap: spacing.sm,
          }}
        >
          {rows.map((row) => (
            <View key={row.key} style={{ gap: 2 }}>
              <View style={{ flexDirection: 'row', justifyContent: 'space-between', gap: spacing.sm }}>
                <Text style={[typography.caption, { color: colors.text, flexShrink: 1 }]}>
                  {row.label}
                </Text>
                <Text style={[typography.caption, typography.tabular, { color: colors.text }]}>
                  {row.turns}
                </Text>
              </View>
              <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                {row.cost}
              </Text>
            </View>
          ))}
        </View>
      ) : null}
    </View>
  );
}
