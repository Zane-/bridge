import { Image } from 'expo-image';
import React, { useMemo, useState } from 'react';
import { Text, View } from 'react-native';

import { getInitials, sanitizeHttpUrl } from '@/lib/format';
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
  const [imgFailed, setImgFailed] = useState(false);

  const remoteUrl = !imgFailed ? sanitizeHttpUrl(avatarUrl) : null;
  const localAsset = getLocalFallbackAsset(name, agentId);
  const initials = getInitials(name || agentId || '?');
  const dotSize = Math.max(8, Math.round(size * 0.28));

  const source = useMemo(
    () => (remoteUrl ? { uri: remoteUrl } : localAsset),
    [remoteUrl, localAsset],
  );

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
            if (remoteUrl) setImgFailed(true);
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
