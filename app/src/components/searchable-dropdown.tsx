import React, { useMemo, useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';

import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export interface DropdownOption {
  /** Option identifier (`null` represents the clear/none/default choice). */
  value: string | null;
  label: string;
  subtitle?: string;
  badge?: { label: string; tone?: BadgeTone };
}

export interface SearchableDropdownProps {
  options: DropdownOption[];
  value: string | null;
  onChange: (value: string | null) => void;
  placeholder: string;
  searchPlaceholder?: string;
  open: boolean;
  onToggleOpen: () => void;
  maxMenuHeight?: number;
  accessibilityLabel?: string;
}

/**
 * Scalable vertically-scrollable dropdown picker with optional search filter.
 * Replaces non-scaling horizontal pill strips for Milestones, Parent Tasks, and long option lists.
 */
export function SearchableDropdown({
  options,
  value,
  onChange,
  placeholder,
  searchPlaceholder = 'Filter options…',
  open,
  onToggleOpen,
  maxMenuHeight = 220,
  accessibilityLabel,
}: SearchableDropdownProps) {
  const { colors } = useAppTheme();
  const [query, setQuery] = useState('');

  const selectedOption = useMemo(
    () => options.find((opt) => opt.value === value) ?? null,
    [options, value],
  );

  const filteredOptions = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return options;
    return options.filter(
      (opt) =>
        opt.label.toLowerCase().includes(q) ||
        (opt.subtitle ? opt.subtitle.toLowerCase().includes(q) : false) ||
        (opt.badge ? opt.badge.label.toLowerCase().includes(q) : false),
    );
  }, [options, query]);

  const showSearch = options.length > 4;

  const handleSelect = (nextValue: string | null) => {
    onChange(nextValue);
    setQuery('');
    onToggleOpen();
  };

  return (
    <View style={{ gap: 6 }}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={accessibilityLabel ?? placeholder}
        accessibilityState={{ expanded: open }}
        onPress={() => {
          if (open) setQuery('');
          onToggleOpen();
        }}
        style={({ pressed }) => ({
          minHeight: 42,
          paddingHorizontal: spacing.md,
          paddingVertical: 8,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          backgroundColor: colors.canvas,
          borderWidth: 1,
          borderColor: open ? colors.accentBorder : colors.border,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          opacity: pressed ? 0.85 : 1,
        })}
      >
        <View
          style={{
            flex: 1,
            minWidth: 0,
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.xs + 2,
          }}
        >
          {selectedOption?.badge ? (
            <Badge label={selectedOption.badge.label} tone={selectedOption.badge.tone ?? 'neutral'} />
          ) : null}
          <Text
            numberOfLines={1}
            style={[
              typography.subhead,
              {
                flex: 1,
                color:
                  selectedOption && selectedOption.value !== null
                    ? colors.text
                    : colors.textSecondary,
                fontWeight: selectedOption && selectedOption.value !== null ? '600' : '500',
              },
            ]}
          >
            {selectedOption ? selectedOption.label : placeholder}
          </Text>
        </View>
        <Icon
          name={open ? 'chevron-up' : 'chevron-down'}
          size={14}
          color={open ? colors.accent : colors.textMuted}
        />
      </Pressable>

      {open ? (
        <View
          style={{
            backgroundColor: colors.surfaceRaised,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.accentBorder,
            overflow: 'hidden',
          }}
        >
          {showSearch ? (
            <View
              style={{
                padding: spacing.xs + 2,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
              }}
            >
              <BridgeTextInput
                value={query}
                onChangeText={setQuery}
                placeholder={searchPlaceholder}
                placeholderTextColor={colors.textMuted}
                autoCorrect={false}
                autoCapitalize="none"
                style={{
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 7,
                  fontSize: 13,
                }}
              />
            </View>
          ) : null}

          <ScrollView
            nestedScrollEnabled
            keyboardShouldPersistTaps="handled"
            showsVerticalScrollIndicator
            style={{ maxHeight: maxMenuHeight }}
            contentContainerStyle={{ paddingVertical: 4 }}
          >
            {filteredOptions.length === 0 ? (
              <View style={{ paddingHorizontal: spacing.md, paddingVertical: spacing.md }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  No matches found
                </Text>
              </View>
            ) : (
              filteredOptions.map((opt, idx) => {
                const isSelected = opt.value === value;
                return (
                  <Pressable
                    key={opt.value ?? '__none__'}
                    accessibilityRole="button"
                    accessibilityState={{ selected: isSelected }}
                    onPress={() => handleSelect(opt.value)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: 9,
                      backgroundColor: isSelected
                        ? colors.accentSoft
                        : pressed
                          ? colors.surfaceMuted
                          : 'transparent',
                      borderTopWidth: idx === 0 ? 0 : 1,
                      borderTopColor: colors.border,
                    })}
                  >
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 6,
                          flexWrap: 'wrap',
                        }}
                      >
                        {opt.badge ? (
                          <Badge label={opt.badge.label} tone={opt.badge.tone ?? 'neutral'} />
                        ) : null}
                        <Text
                          numberOfLines={2}
                          style={[
                            typography.subhead,
                            {
                              flexShrink: 1,
                              color: isSelected ? colors.accent : colors.text,
                              fontWeight: isSelected ? '600' : '500',
                            },
                          ]}
                        >
                          {opt.label}
                        </Text>
                      </View>
                      {opt.subtitle ? (
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textMuted }]}
                        >
                          {opt.subtitle}
                        </Text>
                      ) : null}
                    </View>
                    {isSelected ? <Icon name="check" size={14} color={colors.accent} /> : null}
                  </Pressable>
                );
              })
            )}
          </ScrollView>
        </View>
      ) : null}
    </View>
  );
}
