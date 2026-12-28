import React from 'react';
import { Pressable, Text, View } from 'react-native';

import {
  BridgeFilterActiveTags,
  BridgeFilterDropdown,
  type BridgeFilterSection,
} from '@/components/bridge-filter-dropdown';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export interface ListFilterHeaderProps {
  query: string;
  onChangeQuery: (next: string) => void;
  placeholder: string;
  clearLabel?: string;
  rightAction?: React.ReactNode;
  filterSections: BridgeFilterSection[];
  /** Optional compact control rendered immediately to the right of the Filter dropdown. */
  secondaryControl?: React.ReactNode;
  summary?: React.ReactNode;
  /** Optional max width to align with centered desktop list bodies. */
  maxWidth?: number;
  /** Render active removable filter pills below the filter row (default: true). */
  showActiveTags?: boolean;
}

/**
 * Shared pinned flush header used across Work (Tasks, Milestones, Goals),
 * Reviews, and Files Explorer so search, primary CTA, unified dropdown filter,
 * active filter tags, and quiet tabular stats share one exact visual language.
 *
 * Merges seamlessly below a `colors.surface` tab switcher with no double seam.
 */
export function ListFilterHeader({
  query,
  onChangeQuery,
  placeholder,
  clearLabel = 'Clear search',
  rightAction,
  filterSections,
  secondaryControl,
  summary,
  maxWidth,
  showActiveTags = true,
}: ListFilterHeaderProps) {
  const { colors } = useAppTheme();

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderBottomWidth: 1,
        borderBottomColor: colors.border,
        paddingTop: spacing.sm,
        paddingBottom: spacing.sm,
      }}
    >
      <View
        style={{
          paddingHorizontal: spacing.lg,
          gap: spacing.sm,
          width: '100%',
          ...(maxWidth ? { maxWidth, alignSelf: 'center' as const } : null),
        }}
      >
        {/* Row 1: Rounded search pill + optional primary action */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flex: 1,
              minWidth: 0,
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs + 2,
              backgroundColor: colors.canvas,
              borderRadius: radius.full,
              borderWidth: 1,
              borderColor: query.trim() ? colors.accentBorder : colors.border,
              paddingLeft: spacing.md,
              paddingRight: spacing.xs + 2,
              minHeight: 38,
            }}
          >
            <Icon name="search" size={15} color={colors.textMuted} />
            <BridgeTextInput
              value={query}
              onChangeText={onChangeQuery}
              placeholder={placeholder}
              placeholderTextColor={colors.textMuted}
              autoCorrect={false}
              autoCapitalize="none"
              returnKeyType="search"
              style={{
                flex: 1,
                alignSelf: 'stretch',
                color: colors.text,
                fontSize: 14,
                paddingVertical: 0,
                minWidth: 0,
              }}
            />
            {query.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={clearLabel}
                onPress={() => onChangeQuery('')}
                hitSlop={8}
                style={({ pressed }) => ({
                  width: 24,
                  height: 24,
                  borderRadius: radius.full,
                  alignItems: 'center',
                  justifyContent: 'center',
                  backgroundColor: colors.neutralSoft,
                  opacity: pressed ? 0.7 : 1,
                })}
              >
                <Icon name="close" size={12} color={colors.textSecondary} />
              </Pressable>
            ) : null}
          </View>

          {rightAction}
        </View>

        {/* Row 2: Unified Filter Dropdown + Optional Secondary Control + Quiet Summary Readout */}
        <View style={{ gap: spacing.xs }}>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs + 2,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                flexWrap: 'wrap',
                gap: spacing.xs + 2,
              }}
            >
              <BridgeFilterDropdown sections={filterSections} align="left" compact />
              {secondaryControl}
            </View>
            {typeof summary === 'string' ? (
              <Text
                numberOfLines={1}
                style={[
                  typography.caption,
                  typography.tabular,
                  { color: colors.textMuted, flexShrink: 1 },
                ]}
              >
                {summary}
              </Text>
            ) : (
              summary ?? null
            )}
          </View>

          {showActiveTags ? <BridgeFilterActiveTags sections={filterSections} /> : null}
        </View>
      </View>
    </View>
  );
}
