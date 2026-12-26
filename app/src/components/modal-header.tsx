import React from 'react';
import { Platform, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { spacing, typography, useAppTheme } from '@/theme';

/**
 * Shared modal/sheet navigation header with true geometric centering.
 *
 * The centered title overlay uses `position: 'absolute'` spanning the full header width
 * (with symmetric left/right clearance), so the title always aligns pixel-for-pixel with
 * the iOS sheet grabber regardless of unequal left/right action button widths.
 */
export function ModalHeader({
  title,
  subtitle,
  align = 'center',
  left,
  right,
  centerClearance = 104,
}: {
  title?: string;
  subtitle?: string | null;
  /** `'center'` puts the title in a geometrically centered overlay; `'left'` aligns with left slot. */
  align?: 'center' | 'left';
  left?: React.ReactNode;
  right?: React.ReactNode;
  /** Symmetric horizontal clearance (px) reserved for left/right controls when `align="center"`. */
  centerClearance?: number;
}) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  // Native iOS modal pageSheet sits below the Dynamic Island already; avoid double top padding.
  const topPadding = Platform.OS === 'ios' ? spacing.sm : insets.top;

  return (
    <View
      style={{
        paddingTop: topPadding,
        backgroundColor: colors.surface,
        borderBottomWidth: 1,
        borderBottomColor: colors.border,
      }}
    >
      {Platform.OS === 'ios' ? (
        <View
          style={{
            width: 38,
            height: 4,
            borderRadius: 2,
            backgroundColor: colors.neutralBorder,
            alignSelf: 'center',
            marginBottom: 4,
          }}
        />
      ) : null}

      <View
        style={{
          position: 'relative',
          minHeight: 52,
          paddingHorizontal: spacing.lg,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', zIndex: 2 }}>
          {left}
          {align === 'left' && title ? (
            <View style={{ gap: 1 }}>
              <Text numberOfLines={1} style={[typography.title, { color: colors.text }]}>
                {title}
              </Text>
              {subtitle ? (
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {subtitle}
                </Text>
              ) : null}
            </View>
          ) : null}
        </View>

        {align === 'center' && title ? (
          <View
            pointerEvents="none"
            style={{
              position: 'absolute',
              left: centerClearance,
              right: centerClearance,
              top: 0,
              bottom: 0,
              alignItems: 'center',
              justifyContent: 'center',
              zIndex: 1,
            }}
          >
            <Text
              numberOfLines={1}
              style={[typography.headline, { color: colors.text, textAlign: 'center' }]}
            >
              {title}
            </Text>
            {subtitle ? (
              <Text
                numberOfLines={1}
                style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}
              >
                {subtitle}
              </Text>
            ) : null}
          </View>
        ) : null}

        <View style={{ flexDirection: 'row', alignItems: 'center', zIndex: 2 }}>
          {right}
        </View>
      </View>
    </View>
  );
}
