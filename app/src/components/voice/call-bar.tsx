import { usePathname, useRouter } from 'expo-router';
import React from 'react';
import { Platform, Pressable, Text, useWindowDimensions, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import {
  countOpenProposals,
  formatCallDuration,
  getActiveSpeakerLine,
  getCallHealthSummary,
  isCallParticipantPresent,
  shouldShowCallBar,
} from '@/lib/voice';
import { useBridgeStore } from '@/state/bridge-store';
import {
  useCallNowTick,
  useVoiceAvailability,
  useVoiceCaptions,
  useVoiceStore,
} from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

import { CallControlsCapsule } from './call-controls-capsule';

/**
 * Lightweight visibility hook backed by `VoiceAvailabilityContext` (never re-renders on captions).
 * Tracks `barCall` (active audio call first, else active project's call) and hides only on that
 * call's own screen so controls stay reachable after switching projects or opening another call.
 */
export function useIsCallBarVisible(): boolean {
  const pathname = usePathname();
  const { voiceEnabled, barCall } = useVoiceAvailability();
  return shouldShowCallBar({
    isWeb: Platform.OS === 'web',
    voiceEnabled,
    barCall,
    pathname,
  });
}

/**
 * Persistent mini Call Bar shown while browsing Activity, Chat, Reviews, Work, or another call.
 * Matches approved Mockup v4 (`voice-huddles-mockup-v4.html`) and stays crisp at 375px.
 */
export function PersistentCallBar() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const pathname = usePathname();
  const router = useRouter();
  const { caller, showToast } = useBridgeStore();
  const {
    voiceEnabled,
    barCall,
    proposalsByCallId,
    busyCallId,
    mediaAvailable,
    audioCallId,
    audioConnected,
    audioConnecting,
    audioReconnecting,
    audioMuted,
    audioMicStarting,
    audioCanPlayback,
    micMode,
    micMuted,
    pttHeld,
    toggleMicMuted,
    setPttHeld,
    resumeAudioPlayback,
    leaveCall,
  } = useVoiceStore();
  const { lines, updatedAtByKey, activeAudioSpeakers } = useVoiceCaptions(barCall?.id);

  const visible = shouldShowCallBar({
    isWeb: Platform.OS === 'web',
    voiceEnabled,
    barCall,
    pathname,
  });
  const nowMs = useCallNowTick(visible);

  if (!visible || !barCall) return null;

  const isCompact = width < 520;
  const proposals = proposalsByCallId[barCall.id] ?? [];
  const speakerLine = getActiveSpeakerLine(lines, updatedAtByKey, nowMs);
  const openProposals = countOpenProposals(proposals);
  const health = getCallHealthSummary(barCall);
  const inCall = Boolean(
    caller?.agent_id && isCallParticipantPresent(barCall, caller.agent_id, 'human'),
  );
  const audioOnThisCall = audioCallId === barCall.id && audioConnected;
  const audioConnectingThisCall = audioCallId === barCall.id && audioConnecting;
  const audioReconnectingThisCall = audioCallId === barCall.id && audioReconnecting;
  const effectiveMicMuted = audioOnThisCall && micMode === 'open' ? audioMuted : micMuted;
  const micStartingThisCall = audioOnThisCall && audioMicStarting;
  const playbackBlocked = audioOnThisCall && !audioCanPlayback;
  const duration = formatCallDuration(barCall.started_at, barCall.ended_at, nowMs);
  const dotColor = health?.anyDown
    ? colors.warning
    : playbackBlocked || (inCall && mediaAvailable && !audioOnThisCall && !audioConnectingThisCall)
      ? colors.warning
      : colors.success;

  const statusParts: string[] = [];
  if (speakerLine) {
    statusParts.push(`${speakerLine.speaker} speaking`);
  } else if (audioOnThisCall && activeAudioSpeakers.length > 0) {
    statusParts.push(`${activeAudioSpeakers[0].handle} speaking`);
  } else if (playbackBlocked) {
    statusParts.push('Audio blocked');
  } else if (audioConnectingThisCall) {
    statusParts.push('Connecting audio');
  } else if (audioReconnectingThisCall) {
    statusParts.push('Reconnecting audio');
  } else if (micStartingThisCall && micMode === 'open') {
    statusParts.push('Starting mic');
  } else if (inCall && mediaAvailable && !audioOnThisCall) {
    statusParts.push('No audio');
  } else if (health?.anyDown) {
    statusParts.push(health.label);
  }
  if (openProposals > 0) {
    statusParts.push(`${openProposals} open proposal${openProposals === 1 ? '' : 's'}`);
  }
  if (!inCall && statusParts.length === 0) {
    statusParts.push('Active call');
  }
  const subtitle = statusParts.length > 0 ? ` · ${statusParts.join(' · ')}` : '';

  const openCallScreen = () => {
    router.push(`/call/${encodeURIComponent(barCall.id)}` as never);
  };

  const handleLeave = () => {
    void leaveCall(barCall.id)
      .then(() => {
        showToast('Left call — undecided proposals stay available', 'info');
      })
      .catch((err) => {
        showToast(err instanceof Error ? err.message : 'Could not leave call', 'danger');
      });
  };

  return (
    <View
      style={{
        paddingTop: insets.top + spacing.xs + 2,
        paddingBottom: spacing.xs + 2,
        paddingLeft: Math.max(spacing.md, insets.left),
        paddingRight: Math.max(spacing.md, insets.right),
        backgroundColor: colors.canvas,
        borderBottomWidth: 1,
        borderBottomColor: colors.borderSubtle,
        zIndex: 30,
      }}
    >
      <View
        accessibilityRole="summary"
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          paddingVertical: 6,
          paddingLeft: spacing.md,
          paddingRight: 8,
          borderRadius: radius.full,
          backgroundColor: colors.surface,
          borderWidth: 1,
          borderColor: health?.anyDown ? colors.warningBorder : colors.accentBorder,
          flexWrap: 'nowrap',
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`Open call in ${barCall.project_slug}, ${duration}`}
          onPress={openCallScreen}
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
            flex: 1,
            minWidth: 0,
          }}
        >
          <View
            style={{
              width: 8,
              height: 8,
              borderRadius: 4,
              backgroundColor: dotColor,
              flexShrink: 0,
            }}
          />
          <Text
            numberOfLines={1}
            style={[
              typography.subhead,
              typography.tabular,
              {
                color: colors.text,
                fontWeight: '600',
                fontSize: 13,
                flexShrink: 1,
              },
            ]}
          >
            {`${barCall.title || barCall.project_slug} · ${duration}`}
            {!isCompact && subtitle ? (
              <Text style={{ color: colors.textMuted, fontWeight: '500' }}>{subtitle}</Text>
            ) : null}
          </Text>
          {!isCompact ? (
            <Text
              numberOfLines={1}
              style={[
                typography.caption,
                { color: colors.textMuted, flexShrink: 0 },
              ]}
            >
              Transcribed
            </Text>
          ) : null}
        </Pressable>

        {playbackBlocked ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Enable call audio playback"
            onPress={() => void resumeAudioPlayback()}
            style={({ pressed }) => ({
              paddingHorizontal: spacing.sm,
              paddingVertical: 5,
              borderRadius: radius.full,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
              flexShrink: 0,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.warning, fontWeight: '700', fontSize: 11 }]}>
              Enable audio
            </Text>
          </Pressable>
        ) : null}

        <CallControlsCapsule
          compact
          isActive
          inCall={inCall}
          mediaAvailable={mediaAvailable}
          audioConnected={audioOnThisCall}
          micStarting={micStartingThisCall}
          micMode={micMode}
          micMuted={effectiveMicMuted}
          pttHeld={pttHeld}
          busy={busyCallId === barCall.id}
          showModeAndInfo={false}
          onToggleMute={toggleMicMuted}
          onPttChange={setPttHeld}
          onOpenCall={openCallScreen}
          onLeave={handleLeave}
        />
      </View>
    </View>
  );
}
