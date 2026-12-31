import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import Animated, {
  Easing,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withSpring,
  withTiming,
} from 'react-native-reanimated';

import { Icon, type IconName } from '@/components/icon';
import { radius, spacing, typography, useAppTheme, type BridgePalette } from '@/theme';

export type BridgeFilterTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger';

export interface BridgeFilterOption {
  id: string;
  label: string;
  count?: number | null;
  icon?: IconName;
  /** Semantic tone for the option glyph and active count. */
  tone?: BridgeFilterTone;
}

export interface BridgeFilterSection {
  id: string;
  label: string;
  /** When true, options behave as checkboxes; catchAllIds act mutually exclusive. */
  multi?: boolean;
  options: BridgeFilterOption[];
  selected: string[];
  defaultValue: string[];
  /** Values that clear other selections when chosen (defaults to ['all']). */
  catchAllIds?: string[];
  onChange: (next: string[]) => void;
}

const EASE_OUT = Easing.bezier(0.23, 1, 0.32, 1);

function resolveToneColor(tone: BridgeFilterTone | undefined, colors: BridgePalette): string {
  switch (tone) {
    case 'accent':
      return colors.accent;
    case 'success':
      return colors.success;
    case 'warning':
      return colors.warning;
    case 'danger':
      return colors.danger;
    case 'neutral':
    default:
      return colors.textSecondary;
  }
}

export function isSectionNonDefault(section: BridgeFilterSection): boolean {
  if (section.selected.length !== section.defaultValue.length) return true;
  const a = [...section.selected].sort().join('\0');
  const b = [...section.defaultValue].sort().join('\0');
  return a !== b;
}

export function formatSectionSummary(section: BridgeFilterSection): string {
  const cur = section.selected.length > 0 ? section.selected : section.defaultValue;
  if (cur.length === 1) {
    const found = section.options.find((o) => o.id === cur[0]);
    return found ? found.label : cur[0]!;
  }
  return `${cur.length} selected`;
}

export function toggleBridgeFilterOption(
  section: BridgeFilterSection,
  optionId: string,
): string[] {
  const cur = section.selected.length > 0 ? section.selected : section.defaultValue;
  if (!section.multi) {
    return [optionId];
  }
  const catchAll = new Set(section.catchAllIds ?? ['all']);
  if (catchAll.has(optionId)) {
    return [optionId];
  }
  let next = cur.filter((id) => !catchAll.has(id));
  if (next.includes(optionId)) {
    next = next.filter((id) => id !== optionId);
  } else {
    next = [...next, optionId];
  }
  return next.length === 0 ? [...section.defaultValue] : next;
}

interface AnchorRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface BridgeFilterDropdownProps {
  sections: BridgeFilterSection[];
  /** Optional override for the trigger button prefix (defaults to section label on 1D or "Filter" on multi-D). */
  triggerLabel?: string;
  /** Prefer aligning the popover to the left or right edge of the trigger. */
  align?: 'left' | 'right';
  /** Compact height variant (34px vs 38px). */
  compact?: boolean;
  /** Optional callback triggered when Reset is tapped (in addition to resetting every section). */
  onResetAll?: () => void;
}

/**
 * Reusable Option-A connected springy dropdown filter used across Bridge (Goals, Tasks, Reviews,
 * Sessions, Files). Supports single-select radio sections, multi-select checkbox sections, semantic
 * glyphs per option, live counts, and non-clipping portal placement on iOS and Web.
 */
export function BridgeFilterDropdown({
  sections,
  triggerLabel,
  align = 'left',
  compact = false,
  onResetAll,
}: BridgeFilterDropdownProps) {
  const { colors } = useAppTheme();
  const { width: winW, height: winH } = useWindowDimensions();
  const reducedMotion = useReducedMotion();

  const triggerRef = useRef<React.ComponentRef<typeof View>>(null);
  const [open, setOpen] = useState(false);
  const [anchor, setAnchor] = useState<AnchorRect | null>(null);

  const progress = useSharedValue(0);

  const isSingleSection = sections.length === 1;
  const primarySection = sections[0];

  const nonDefaultSections = useMemo(
    () => sections.filter((s) => isSectionNonDefault(s)),
    [sections],
  );

  const activeBadgeCount = useMemo(() => {
    let total = 0;
    for (const s of nonDefaultSections) {
      total += Math.max(1, s.selected.length);
    }
    return total;
  }, [nonDefaultSections]);

  const hasNonDefault = nonDefaultSections.length > 0;

  // Trigger display text & leading glyph
  const singleSelectedOption = useMemo(() => {
    if (!isSingleSection || !primarySection || primarySection.selected.length !== 1) return null;
    return primarySection.options.find((o) => o.id === primarySection.selected[0]) ?? null;
  }, [isSingleSection, primarySection]);

  const buttonText = useMemo(() => {
    if (isSingleSection && primarySection) {
      const prefix = triggerLabel ?? primarySection.label;
      const summary = formatSectionSummary(primarySection);
      const countSuffix =
        singleSelectedOption?.count != null ? ` (${singleSelectedOption.count})` : '';
      return `${prefix}: ${summary}${countSuffix}`;
    }
    return triggerLabel ?? 'Filter';
  }, [isSingleSection, primarySection, singleSelectedOption, triggerLabel]);

  const animateOpen = useCallback(() => {
    if (reducedMotion) {
      progress.set(1);
    } else {
      progress.set(0);
      progress.set(withSpring(1, { duration: 240, dampingRatio: 0.86 }));
    }
  }, [progress, reducedMotion]);

  useEffect(() => {
    if (open) {
      animateOpen();
    }
  }, [animateOpen, open]);

  const closeMenu = useCallback(() => {
    if (reducedMotion) {
      setOpen(false);
      return;
    }
    progress.set(withTiming(0, { duration: 140, easing: EASE_OUT }));
    setTimeout(() => setOpen(false), 120);
  }, [progress, reducedMotion]);

  const handleOpen = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    const node = triggerRef.current;
    if (node && typeof node.measureInWindow === 'function') {
      node.measureInWindow((x, y, width, height) => {
        setAnchor({ x, y, width, height });
        setOpen(true);
      });
    } else {
      setAnchor({ x: 16, y: 120, width: 140, height: 36 });
      setOpen(true);
    }
  };

  const handleOptionPress = (section: BridgeFilterSection, optionId: string) => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    const next = toggleBridgeFilterOption(section, optionId);
    section.onChange(next);
    // In a single-section, single-select menu, selecting an option applies and closes immediately.
    if (isSingleSection && !section.multi) {
      closeMenu();
    }
  };

  const handleReset = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    for (const s of sections) {
      s.onChange([...s.defaultValue]);
    }
    onResetAll?.();
  };

  // Compute safe popover bounds clamped to viewport.
  const menuWidth = Math.min(288, Math.max(220, winW - 24));
  const rawLeft = anchor
    ? align === 'right'
      ? anchor.x + anchor.width - menuWidth
      : anchor.x
    : 12;
  const menuLeft = Math.max(12, Math.min(rawLeft, winW - menuWidth - 12));

  const spaceBelow = anchor ? winH - (anchor.y + anchor.height + 16) : 360;
  const spaceAbove = anchor ? anchor.y - 24 : 360;
  const openUpward = spaceBelow < 220 && spaceAbove > spaceBelow;
  const maxListHeight = Math.max(
    160,
    Math.min(340, (openUpward ? spaceAbove : spaceBelow) - 72),
  );

  const popoverStyle = useAnimatedStyle(() => {
    const p = progress.get();
    const offset = openUpward ? (1 - p) * 8 : (1 - p) * -8;
    return {
      opacity: p,
      transform: [{ translateY: offset }, { scale: 0.96 + 0.04 * p }],
    };
  });

  const triggerActive = hasNonDefault || open;
  const triggerIcon: IconName =
    isSingleSection && hasNonDefault && singleSelectedOption?.icon
      ? singleSelectedOption.icon
      : 'filter';

  return (
    <View ref={triggerRef} collapsable={false}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={buttonText}
        accessibilityState={{ expanded: open }}
        onPress={open ? closeMenu : handleOpen}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          gap: 6,
          minHeight: compact ? 34 : 38,
          paddingHorizontal: compact ? spacing.sm + 2 : spacing.md,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          backgroundColor: triggerActive ? colors.accentSoft : colors.surface,
          borderWidth: 1,
          borderColor: triggerActive ? colors.accentBorder : colors.border,
          opacity: pressed ? 0.78 : 1,
          maxWidth: '100%',
        })}
      >
        <Icon
          name={triggerIcon}
          size={14}
          color={triggerActive ? colors.accent : colors.textSecondary}
        />
        <Text
          numberOfLines={1}
          style={[
            typography.caption,
            {
              color: triggerActive ? colors.accent : colors.text,
              fontWeight: '600',
              fontSize: compact ? 12.5 : 13,
              flexShrink: 1,
            },
          ]}
        >
          {buttonText}
        </Text>
        {!isSingleSection && activeBadgeCount > 0 ? (
          <View
            style={{
              minWidth: 18,
              height: 18,
              paddingHorizontal: 5,
              borderRadius: radius.full,
              backgroundColor: colors.accent,
              alignItems: 'center',
              justifyContent: 'center',
            }}
          >
            <Text
              style={[
                typography.caption,
                typography.tabular,
                { color: colors.onAccent, fontSize: 11, fontWeight: '700' },
              ]}
            >
              {activeBadgeCount}
            </Text>
          </View>
        ) : null}
        <Icon
          name={open ? 'chevron-up' : 'chevron-down'}
          size={12}
          color={triggerActive ? colors.accent : colors.textMuted}
        />
      </Pressable>

      {open ? (
        <Modal
          visible
          transparent
          animationType="none"
          onRequestClose={closeMenu}
        >
          <Pressable
            onPress={closeMenu}
            style={{ flex: 1, backgroundColor: 'rgba(5, 9, 18, 0.24)' }}
          >
            <Animated.View
              style={[
                popoverStyle,
                {
                  position: 'absolute',
                  left: menuLeft,
                  width: menuWidth,
                  ...(openUpward && anchor
                    ? { bottom: winH - anchor.y + 6 }
                    : { top: (anchor ? anchor.y + anchor.height : 120) + 6 }),
                  backgroundColor: colors.surface,
                  borderRadius: radius.lg,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: spacing.xs + 2,
                  boxShadow: colors.shadowCard,
                },
              ]}
            >
              <Pressable onPress={(e) => e.stopPropagation()}>
                <ScrollView
                  bounces={false}
                  showsVerticalScrollIndicator
                  style={{ maxHeight: maxListHeight }}
                  contentContainerStyle={{ gap: spacing.xs }}
                >
                  {sections.map((section, sIdx) => (
                    <View
                      key={section.id}
                      style={{
                        gap: 2,
                        paddingTop: sIdx > 0 ? spacing.xs + 2 : 0,
                        borderTopWidth: sIdx > 0 ? 1 : 0,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 4,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: colors.textMuted,
                              fontWeight: '700',
                              fontSize: 11,
                              textTransform: 'uppercase',
                              letterSpacing: 0.6,
                            },
                          ]}
                        >
                          {section.label}
                        </Text>
                        {section.multi ? (
                          <Text style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}>
                            Multi-select
                          </Text>
                        ) : null}
                      </View>

                      {section.options.map((opt) => {
                        const selected = section.selected.includes(opt.id);
                        const glyphColor = selected
                          ? opt.tone && opt.tone !== 'neutral'
                            ? resolveToneColor(opt.tone, colors)
                            : colors.accent
                          : resolveToneColor(opt.tone, colors);

                        return (
                          <Pressable
                            key={opt.id}
                            accessibilityRole={section.multi ? 'checkbox' : 'radio'}
                            accessibilityState={{
                              checked: section.multi ? selected : undefined,
                              selected: !section.multi ? selected : undefined,
                            }}
                            onPress={() => handleOptionPress(section, opt.id)}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: spacing.sm,
                              paddingHorizontal: spacing.sm,
                              paddingVertical: 8,
                              borderRadius: radius.sm,
                              backgroundColor: selected
                                ? colors.accentSoft
                                : pressed
                                  ? colors.surfaceRaised
                                  : 'transparent',
                            })}
                          >
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: spacing.xs + 2,
                                flex: 1,
                                minWidth: 0,
                              }}
                            >
                              {section.multi ? (
                                <View
                                  style={{
                                    width: 17,
                                    height: 17,
                                    borderRadius: 5,
                                    borderWidth: 1.5,
                                    borderColor: selected ? colors.accent : colors.border,
                                    backgroundColor: selected ? colors.accent : 'transparent',
                                    alignItems: 'center',
                                    justifyContent: 'center',
                                    flexShrink: 0,
                                  }}
                                >
                                  {selected ? (
                                    <Icon name="check" size={11} color={colors.onAccent} />
                                  ) : null}
                                </View>
                              ) : (
                                <View
                                  style={{
                                    width: 17,
                                    height: 17,
                                    borderRadius: 9,
                                    borderWidth: 1.5,
                                    borderColor: selected ? colors.accent : colors.border,
                                    alignItems: 'center',
                                    justifyContent: 'center',
                                    flexShrink: 0,
                                  }}
                                >
                                  {selected ? (
                                    <View
                                      style={{
                                        width: 8,
                                        height: 8,
                                        borderRadius: 4,
                                        backgroundColor: colors.accent,
                                      }}
                                    />
                                  ) : null}
                                </View>
                              )}

                              {opt.icon ? (
                                <Icon name={opt.icon} size={14} color={glyphColor} />
                              ) : null}

                              <Text
                                numberOfLines={1}
                                style={[
                                  typography.subhead,
                                  {
                                    color: selected ? colors.text : colors.textSecondary,
                                    fontWeight: selected ? '600' : '500',
                                    fontSize: 13.5,
                                    flex: 1,
                                  },
                                ]}
                              >
                                {opt.label}
                              </Text>
                            </View>

                            {opt.count != null ? (
                              <Text
                                style={[
                                  typography.caption,
                                  typography.tabular,
                                  {
                                    color: selected ? colors.accent : colors.textMuted,
                                    fontWeight: selected ? '700' : '500',
                                    fontSize: 12,
                                  },
                                ]}
                              >
                                {opt.count}
                              </Text>
                            ) : null}
                          </Pressable>
                        );
                      })}
                    </View>
                  ))}
                </ScrollView>

                {/* Footer bar for multi-select or multi-section menus */}
                {(!isSingleSection || primarySection?.multi || hasNonDefault) ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.sm,
                      paddingTop: spacing.xs + 2,
                      paddingBottom: 2,
                      marginTop: spacing.xs,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                    }}
                  >
                    <Pressable
                      accessibilityRole="button"
                      disabled={!hasNonDefault}
                      onPress={handleReset}
                      style={({ pressed }) => ({
                        paddingVertical: 5,
                        paddingHorizontal: 6,
                        opacity: !hasNonDefault ? 0.35 : pressed ? 0.7 : 1,
                      })}
                    >
                      <Text
                        style={[
                          typography.caption,
                          { color: colors.textSecondary, fontWeight: '600' },
                        ]}
                      >
                        Reset
                      </Text>
                    </Pressable>

                    <Pressable
                      accessibilityRole="button"
                      onPress={closeMenu}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.md,
                        paddingVertical: 6,
                        borderRadius: radius.sm,
                        backgroundColor: colors.accent,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <Text
                        style={[
                          typography.caption,
                          { color: colors.onAccent, fontWeight: '700' },
                        ]}
                      >
                        Done
                      </Text>
                    </Pressable>
                  </View>
                ) : null}
              </Pressable>
            </Animated.View>
          </Pressable>
        </Modal>
      ) : null}
    </View>
  );
}

/**
 * Compact removable active-filter tags rendered strictly when non-default filters are applied on
 * multi-section screens (e.g. Tasks, Reviews). Renders nothing when all filters are at default.
 */
export function BridgeFilterActiveTags({
  sections,
  onResetAll,
  clearAllLabel = 'Clear all',
  showResetWhenSingle = false,
}: {
  sections: BridgeFilterSection[];
  onResetAll?: () => void;
  clearAllLabel?: string;
  showResetWhenSingle?: boolean;
}) {
  const { colors } = useAppTheme();
  const active = useMemo(
    () => sections.filter((s) => isSectionNonDefault(s)),
    [sections],
  );

  if (active.length === 0) return null;

  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        flexWrap: 'wrap',
        gap: 6,
      }}
    >
      {active.map((section) => {
        const singleOpt =
          section.selected.length === 1
            ? section.options.find((o) => o.id === section.selected[0])
            : null;
        return (
          <Pressable
            key={section.id}
            accessibilityRole="button"
            accessibilityLabel={`Clear ${section.label} filter`}
            onPress={() => section.onChange([...section.defaultValue])}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 4,
              borderRadius: radius.full,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              opacity: pressed ? 0.72 : 1,
              maxWidth: '100%',
            })}
          >
            {singleOpt?.icon ? (
              <Icon name={singleOpt.icon} size={11} color={colors.accent} />
            ) : null}
            <Text
              numberOfLines={1}
              style={[
                typography.caption,
                { color: colors.accent, fontWeight: '600', fontSize: 11.5, flexShrink: 1 },
              ]}
            >
              {`${section.label}: ${formatSectionSummary(section)}`}
            </Text>
            <Icon name="close" size={11} color={colors.accent} />
          </Pressable>
        );
      })}
      {active.length > 1 || (showResetWhenSingle && active.length > 0) ? (
        <Pressable
          accessibilityRole="button"
          onPress={() => {
            for (const s of sections) {
              s.onChange([...s.defaultValue]);
            }
            onResetAll?.();
          }}
          style={({ pressed }) => ({
            paddingHorizontal: 6,
            paddingVertical: 4,
            opacity: pressed ? 0.65 : 1,
          })}
        >
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600', fontSize: 11.5 }]}>
            {clearAllLabel}
          </Text>
        </Pressable>
      ) : null}
    </View>
  );
}
