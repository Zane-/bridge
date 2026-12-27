import { Image } from 'expo-image';
import React from 'react';
import { Text, View } from 'react-native';

import { getInitials } from '@/lib/format';
import { useAppTheme } from '@/theme';

const PROJECT_ICON_BRIDGE = require('@/assets/images/bridge.png');
const PROJECT_ICON_PENNY = require('@/assets/images/penny.png');

export interface ProjectIconProps {
  slug?: string | null;
  name?: string | null;
  size?: number;
}

function getBundledProjectAsset(slug?: string | null, name?: string | null): number | null {
  const key = (slug || name || '').trim().toLowerCase();
  if (key === 'bridge') return PROJECT_ICON_BRIDGE;
  if (key === 'penny') return PROJECT_ICON_PENNY;
  return null;
}

/**
 * Project identity emblem used in the top-bar switcher, project picker modal, and Settings.
 * Renders the bundled app icon when available (`bridge`, `penny`) and falls back to crisp
 * 2-character initials (matching Avatar fallback behavior) for any other project.
 */
export const ProjectIcon = React.memo(function ProjectIcon({
  slug,
  name,
  size = 24,
}: ProjectIconProps) {
  const { colors } = useAppTheme();
  const asset = getBundledProjectAsset(slug, name);
  const cornerRadius = Math.max(5, Math.round(size * 0.27));
  const initials = getInitials(name || slug || 'PR', 'PR');

  if (asset) {
    return (
      <View
        style={{
          width: size,
          height: size,
          borderRadius: cornerRadius,
          borderCurve: 'continuous',
          overflow: 'hidden',
          borderWidth: 1,
          borderColor: colors.border,
          backgroundColor: colors.canvas,
          flexShrink: 0,
        }}
      >
        <Image
          source={asset}
          style={{ width: size - 2, height: size - 2 }}
          contentFit="cover"
        />
      </View>
    );
  }

  return (
    <View
      style={{
        width: size,
        height: size,
        borderRadius: cornerRadius,
        borderCurve: 'continuous',
        backgroundColor: colors.accentSoft,
        borderWidth: 1,
        borderColor: colors.accentBorder,
        alignItems: 'center',
        justifyContent: 'center',
        flexShrink: 0,
      }}
    >
      <Text
        style={{
          color: colors.accent,
          fontSize: Math.max(9, Math.round(size * 0.42)),
          fontWeight: '700',
          letterSpacing: -0.2,
        }}
      >
        {initials}
      </Text>
    </View>
  );
});
