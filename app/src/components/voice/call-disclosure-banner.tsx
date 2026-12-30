import React from 'react';
import { Text, View } from 'react-native';

import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call } from '@/types/bridge';

export function CallDisclosureBanner({
  call,
  mediaAvailable,
}: {
  call: Call;
  mediaAvailable: boolean;
}) {
  const { colors } = useAppTheme();

  const workerStatus =
    call.ended_at !== null
      ? 'call ended'
      : call.health?.worker === 'down'
        ? 'offline'
        : call.health?.worker === 'ok'
          ? 'connected'
          : 'unknown';

  const sttTtsStatus =
    call.ended_at !== null
      ? 'inactive'
      : !call.health
        ? 'not reported yet'
        : `STT ${call.health.stt}, TTS ${call.health.tts}`;

  return (
    <View
      accessibilityRole="summary"
      style={{
        marginHorizontal: spacing.md,
        marginBottom: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: spacing.sm + 1,
        borderRadius: radius.md,
        backgroundColor: colors.surfaceMuted,
        borderWidth: 1,
        borderColor: colors.warningBorder,
        gap: 4,
      }}
    >
      <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
        <Text style={{ color: colors.text, fontWeight: '700' }}>
          Live transcription active — audio is not recorded.{' '}
        </Text>
        Audio and masked text go only to configured call services:{' '}
        <Text style={{ color: colors.text, fontWeight: '600' }}>LiveKit</Text> (Tailscale
        transport; echo cancellation &amp; noise suppression default on), the hub&apos;s{' '}
        <Text style={{ color: colors.text, fontWeight: '600' }}>voice worker</Text> ({workerStatus}
        ), and configured{' '}
        <Text style={{ color: colors.text, fontWeight: '600' }}>STT/TTS &amp; router vendors</Text>{' '}
        ({sttTtsStatus}).
      </Text>
      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
        Agents use single-project read-only{' '}
        <Text style={[typography.mono, { fontSize: 11, color: colors.textSecondary }]}>
          bcall_
        </Text>{' '}
        credentials. Speaking never approves tasks, merges, or deploys.
        {!mediaAvailable
          ? ' Browser audio connects once livekit-client is installed.'
          : ''}
      </Text>
    </View>
  );
}
