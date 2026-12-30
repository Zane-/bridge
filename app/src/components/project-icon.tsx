import { Image } from 'expo-image';
import React, { useEffect, useMemo, useState } from 'react';
import { Platform, Text, View } from 'react-native';

import { getInitials, sanitizeHttpUrl } from '@/lib/format';
import { useOptionalBridgeMedia } from '@/state/bridge-store';
import { useAppTheme } from '@/theme';

const PROJECT_ICON_BRIDGE = require('@/assets/images/bridge.png');
const PROJECT_ICON_PENNY = require('@/assets/images/penny.png');

export interface ProjectIconProps {
  slug?: string | null;
  name?: string | null;
  /** Optional explicit override (`null` forces fallback even if the store holds a custom URL). */
  iconUrl?: string | null;
  size?: number;
}

function getBundledProjectAsset(slug?: string | null, name?: string | null): number | null {
  const key = (slug || name || '').trim().toLowerCase();
  if (key === 'bridge') return PROJECT_ICON_BRIDGE;
  if (key === 'penny') return PROJECT_ICON_PENNY;
  return null;
}

function resolveProjectIconUri(
  raw: string | null | undefined,
  serverUrl: string,
): { uri: string; needsHubAuth: boolean } | null {
  const trimmed = raw?.trim();
  if (!trimmed) return null;
  if (
    (trimmed.startsWith('/api/projects/') || trimmed.startsWith('/api/attachments/')) &&
    !trimmed.includes('..') &&
    !trimmed.startsWith('//')
  ) {
    const base = serverUrl.trim().replace(/\/+$/, '');
    return {
      uri: base ? `${base}${trimmed}` : trimmed,
      needsHubAuth: true,
    };
  }
  const safeExternal = sanitizeHttpUrl(trimmed);
  if (safeExternal) {
    return { uri: safeExternal, needsHubAuth: false };
  }
  return null;
}

/**
 * Project identity emblem used in the top-bar switcher, project picker modal, and Settings.
 * Prefers a hub-stored custom project icon when set, falls back to bundled icons, and renders
 * crisp 2-character initials (matching Avatar fallback behavior) for any other project.
 */
export const ProjectIcon = React.memo(function ProjectIcon({
  slug,
  name,
  iconUrl,
  size = 24,
}: ProjectIconProps) {
  const { colors } = useAppTheme();
  const media = useOptionalBridgeMedia();
  const [imgFailed, setImgFailed] = useState(false);

  const slugLower = slug?.trim().toLowerCase() ?? '';
  const effectiveUrl = useMemo(() => {
    if (iconUrl !== undefined) return iconUrl;
    if (!slugLower || !media) return null;
    return media.projectIconUrlBySlug.get(slugLower) ?? null;
  }, [iconUrl, media, slugLower]);

  const resolvedRemote = useMemo(
    () => resolveProjectIconUri(effectiveUrl, media?.serverUrl ?? ''),
    [effectiveUrl, media?.serverUrl],
  );

  useEffect(() => {
    setImgFailed(false);
  }, [resolvedRemote?.uri]);

  const activeRemote = !imgFailed ? resolvedRemote : null;
  const bundledAsset = getBundledProjectAsset(slug, name);
  const cornerRadius = Math.max(5, Math.round(size * 0.27));
  const initials = getInitials(name || slug || 'PR', 'PR');

  const source = useMemo(() => {
    if (activeRemote) {
      if (activeRemote.needsHubAuth && Platform.OS !== 'web' && media?.authToken) {
        return {
          uri: activeRemote.uri,
          headers: { Authorization: `Bearer ${media.authToken}` },
        };
      }
      return { uri: activeRemote.uri };
    }
    return bundledAsset;
  }, [activeRemote, bundledAsset, media?.authToken]);

  if (source) {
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
          source={source}
          style={{ width: size - 2, height: size - 2 }}
          contentFit="cover"
          onError={() => {
            if (activeRemote) setImgFailed(true);
          }}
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
