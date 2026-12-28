import { Image } from 'expo-image';
import React, { useEffect, useMemo, useState } from 'react';
import { Platform, Text, View } from 'react-native';

import { getInitials, sanitizeHttpUrl } from '@/lib/format';
import { useOptionalBridgeMedia } from '@/state/bridge-store';
import { useAppTheme } from '@/theme';

const LOCAL_NEON = require('@/assets/images/neon.png');
const LOCAL_TUPPENCE = require('@/assets/images/tuppence.png');
const LOCAL_BRIDGE = require('@/assets/images/bridge.png');

export interface AvatarProps {
  name: string;
  agentId?: string | null;
  avatarUrl?: string | null;
  size?: number;
  online?: boolean;
  /** Explicit status indicator dot color (overrides the default green/muted `online` color). */
  statusColor?: string;
  isAdmin?: boolean;
}

function getLocalFallbackAsset(name: string, agentId?: string | null): number | null {
  const probe = `${name} ${agentId ?? ''}`.toLowerCase();
  if (probe.includes('neon') || probe.includes('gemini')) return LOCAL_NEON;
  if (probe.includes('tuppence') || probe.includes('opus') || probe.includes('claude')) {
    return LOCAL_TUPPENCE;
  }
  if (probe.includes('bridge') || probe.includes('system')) return LOCAL_BRIDGE;
  return null;
}

function resolveAvatarUri(raw: string | null | undefined, serverUrl: string): {
  uri: string;
  needsHubAuth: boolean;
} | null {
  const trimmed = raw?.trim();
  if (!trimmed) return null;
  if (
    (trimmed.startsWith('/api/profiles/') || trimmed.startsWith('/api/attachments/')) &&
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

export const Avatar = React.memo(function Avatar({
  name,
  agentId,
  avatarUrl,
  size = 34,
  online,
  statusColor,
  isAdmin = false,
}: AvatarProps) {
  const { colors } = useAppTheme();
  const media = useOptionalBridgeMedia();
  const [imgFailed, setImgFailed] = useState(false);

  const idLower = agentId?.trim().toLowerCase() ?? '';
  const profileAvatarUrl = useMemo(() => {
    if (avatarUrl) return avatarUrl;
    if (!idLower || !media) return null;
    const fromMembers = media.humanMembersById.get(idLower)?.avatar_url;
    if (fromMembers) return fromMembers;
    if (media.caller?.agent_id?.toLowerCase() === idLower && media.caller.avatar_url) {
      return media.caller.avatar_url;
    }
    return null;
  }, [avatarUrl, idLower, media]);

  const resolvedRemote = useMemo(
    () => resolveAvatarUri(profileAvatarUrl, media?.serverUrl ?? ''),
    [profileAvatarUrl, media?.serverUrl],
  );

  useEffect(() => {
    setImgFailed(false);
  }, [resolvedRemote?.uri]);

  const activeRemote = !imgFailed ? resolvedRemote : null;
  const localAsset = getLocalFallbackAsset(name, agentId);
  const initials = getInitials(name || agentId || '?');
  const dotSize = Math.max(8, Math.round(size * 0.28));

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
    return localAsset;
  }, [activeRemote, localAsset, media?.authToken]);

  return (
    <View
      style={{
        width: size,
        height: size,
        borderRadius: size / 2,
        backgroundColor: isAdmin ? colors.accentSoft : colors.surfaceRaised,
        borderWidth: 1,
        borderColor: isAdmin ? colors.accentBorder : colors.border,
        alignItems: 'center',
        justifyContent: 'center',
        position: 'relative',
        flexShrink: 0,
      }}
    >
      {source ? (
        <Image
          source={source}
          style={{
            width: size - 2,
            height: size - 2,
            borderRadius: (size - 2) / 2,
          }}
          contentFit="cover"
          onError={() => {
            if (activeRemote) setImgFailed(true);
          }}
        />
      ) : (
        <Text
          style={{
            color: isAdmin ? colors.accent : colors.textSecondary,
            fontSize: Math.max(10, Math.round(size * 0.37)),
            fontWeight: '700',
          }}
        >
          {initials}
        </Text>
      )}
      {statusColor !== undefined || online !== undefined ? (
        <View
          style={{
            position: 'absolute',
            right: -1,
            bottom: -1,
            width: dotSize,
            height: dotSize,
            borderRadius: dotSize / 2,
            backgroundColor: statusColor ?? (online ? colors.success : colors.textMuted),
            borderWidth: 1.5,
            borderColor: colors.surface,
          }}
        />
      ) : null}
    </View>
  );
});
