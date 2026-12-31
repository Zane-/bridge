import React, { useMemo, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import {
  formatStalledPanelHeading,
  formatStalledPrLabel,
  formatStallKindMeta,
  sortStalledItems,
} from '@/lib/stalled-items';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, StalledItem } from '@/types/bridge';

const DEFAULT_VISIBLE_ROWS = 6;

export interface StalledItemsPanelProps {
  items: StalledItem[];
  agents: AgentPresence[];
  onPressItem: (item: StalledItem) => void;
}

export function StalledItemsPanel({ items, agents, onPressItem }: StalledItemsPanelProps) {
  const { colors } = useAppTheme();
  const [collapsed, setCollapsed] = useState(false);
  const [showAll, setShowAll] = useState(false);

  const sortedItems = useMemo(() => sortStalledItems(items), [items]);

  const agentsById = useMemo(() => {
    const map = new Map<string, AgentPresence>();
    for (const agent of agents) {
      map.set(agent.agent_id.toLowerCase(), agent);
    }
    return map;
  }, [agents]);

  if (sortedItems.length === 0) return null;

  const visibleItems = showAll ? sortedItems : sortedItems.slice(0, DEFAULT_VISIBLE_ROWS);
  const hiddenCount = Math.max(0, sortedItems.length - visibleItems.length);

  return (
    <View
      style={{
        backgroundColor: colors.warningSoft,
        borderRadius: radius.lg,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: colors.warningBorder,
        padding: spacing.md,
        gap: spacing.sm,
      }}
    >
      <Pressable
        accessibilityRole="button"
        accessibilityState={{ expanded: !collapsed }}
        accessibilityLabel={`${collapsed ? 'Expand' : 'Collapse'} ${formatStalledPanelHeading(sortedItems.length)}`}
        onPress={() => setCollapsed((v) => !v)}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          opacity: pressed ? 0.78 : 1,
        })}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
          <Icon
            name={collapsed ? 'chevron-right' : 'chevron-down'}
            size={15}
            color={colors.warning}
          />
          <Icon name="alert" size={15} color={colors.warning} />
          <Text
            numberOfLines={1}
            style={[typography.sectionTitle, { color: colors.warning, flexShrink: 1 }]}
          >
            {formatStalledPanelHeading(sortedItems.length)}
          </Text>
        </View>
        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
          {collapsed ? 'Show' : 'Hide'}
        </Text>
      </Pressable>

      {!collapsed ? (
        <View style={{ gap: 6 }}>
          {visibleItems.map((item) => {
            const meta = formatStallKindMeta(item.kind);
            const prLabel = formatStalledPrLabel(item.pr_number);
            const ownerId = item.owner_id?.trim() || null;
            const owner = ownerId ? agentsById.get(ownerId.toLowerCase()) : undefined;
            const ownerLabel = owner?.display_name || ownerId;
            const summaryText = item.summary.trim();

            return (
              <Pressable
                key={`${item.item_id}:${item.kind}`}
                accessibilityRole="button"
                accessibilityLabel={`Open stalled item ${item.title}`}
                onPress={() => onPressItem(item)}
                style={({ pressed }) => ({
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  gap: 5,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: 6,
                      flex: 1,
                      minWidth: 0,
                    }}
                  >
                    <Badge label={meta.label} tone={meta.tone} icon={meta.icon} />
                    {prLabel ? (
                      <Badge label={prLabel} tone="accent" icon="code-branch" mono />
                    ) : null}
                  </View>
                  {item.stale_since ? (
                    <RelativeTime
                      iso={item.stale_since}
                      style={[
                        typography.caption,
                        typography.tabular,
                        { color: colors.textMuted, flexShrink: 0 },
                      ]}
                    />
                  ) : null}
                </View>

                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.sm,
                  }}
                >
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.subhead,
                      { color: colors.text, fontWeight: '600', flex: 1, minWidth: 0 },
                    ]}
                  >
                    {item.title}
                  </Text>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      flexShrink: 0,
                    }}
                  >
                    {ownerId && ownerLabel ? (
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                        <Avatar
                          name={ownerLabel}
                          agentId={ownerId}
                          avatarUrl={owner?.avatar_url}
                          size={18}
                          online={owner?.online}
                        />
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.caption,
                            { color: colors.textSecondary, fontWeight: '600', maxWidth: 120 },
                          ]}
                        >
                          {ownerLabel}
                        </Text>
                      </View>
                    ) : null}
                    <Icon name="chevron-right" size={13} color={colors.textMuted} />
                  </View>
                </View>

                {summaryText ? (
                  <Text
                    numberOfLines={1}
                    style={[typography.caption, { color: colors.textSecondary }]}
                  >
                    {summaryText}
                  </Text>
                ) : null}
              </Pressable>
            );
          })}

          {sortedItems.length > DEFAULT_VISIBLE_ROWS ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => setShowAll((v) => !v)}
              style={({ pressed }) => ({
                alignSelf: 'flex-start',
                paddingVertical: 4,
                paddingHorizontal: spacing.xs,
                opacity: pressed ? 0.72 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                {showAll
                  ? 'Show fewer'
                  : `Show ${hiddenCount} more stalled item${hiddenCount === 1 ? '' : 's'}`}
              </Text>
            </Pressable>
          ) : null}
        </View>
      ) : null}
    </View>
  );
}
