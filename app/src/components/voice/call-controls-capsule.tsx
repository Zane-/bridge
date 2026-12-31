import React from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import type { VoiceMicMode } from '@/lib/voice-media';
import { radius, spacing, useAppTheme } from '@/theme';

function webTitleProp(title: string): object {
  return Platform.OS === 'web' ? { title } : {};
}

export interface CallControlsCapsuleProps {
  compact?: boolean;
  isActive: boolean;
  inCall: boolean;
  mediaAvailable: boolean;
  audioConnected?: boolean;
  micMode: VoiceMicMode;
  micMuted: boolean;
  pttHeld: boolean;
  hasActiveSpeaker?: boolean;
  disclosureOpen?: boolean;
  busy?: boolean;
  showModeAndInfo?: boolean;
  onToggleMode?: () => void;
  onToggleMute: () => void;
  onPttChange?: (held: boolean) => void;
  onToggleDisclosure?: () => void;
  onOpenCall?: () => void;
  onLeave?: () => void;
}

/**
 * Single-line pinned glyph capsule matching approved Mockup v4 (`voice-huddles-mockup-v4.html`).
 * Never wraps at 375px; uses crisp line glyphs with labels for accessibility and desktop tooltips.
 */
export function CallControlsCapsule({
  compact = false,
  isActive,
  inCall,
  mediaAvailable,
  audioConnected = false,
  micMode,
  micMuted,
  pttHeld,
  hasActiveSpeaker = false,
  disclosureOpen = false,
  busy = false,
  showModeAndInfo = true,
  onToggleMode,
  onToggleMute,
  onPttChange,
  onToggleDisclosure,
  onOpenCall,
  onLeave,
}: CallControlsCapsuleProps) {
  const { colors, mode } = useAppTheme();
  const btnSize = compact ? 30 : 32;
  const iconSize = compact ? 14 : 16;
  const dangerFill = mode === 'dark' ? '#e11d48' : '#be123c';

  const isPtt = micMode === 'ptt';
  const liveMic = mediaAvailable && inCall && audioConnected;
  const micDisconnectedInCall = mediaAvailable && inCall && !audioConnected;
  const micActive = liveMic ? (isPtt ? pttHeld : !micMuted) : !isPtt && !micMuted && !micDisconnectedInCall;
  const micDisabled = !isActive || micDisconnectedInCall;

  const micLabel = !mediaAvailable
    ? isPtt
      ? "Push-to-talk preference (audio isn't available in this version yet)"
      : micMuted
        ? "Unmute preference (audio isn't available in this version yet)"
        : "Mute preference (audio isn't available in this version yet)"
    : micDisconnectedInCall
      ? 'Connect audio to use microphone'
      : !inCall
        ? isPtt
          ? 'Push-to-talk mode (join call to talk)'
          : micMuted
            ? 'Unmute before joining'
            : 'Mute before joining'
        : isPtt
          ? pttHeld
            ? 'Talking (release to stop)'
            : 'Hold to talk (or hold Space)'
          : micMuted
            ? 'Unmute microphone'
            : 'Mute microphone';

  const micBg = !mediaAvailable || micDisconnectedInCall
    ? colors.neutralSoft
    : isPtt
      ? liveMic && pttHeld
        ? colors.successSoft
        : 'transparent'
      : micMuted
        ? colors.dangerSoft
        : colors.accentSoft;

  const micBorder = !mediaAvailable || micDisconnectedInCall
    ? colors.neutralBorder
    : isPtt
      ? liveMic && pttHeld
        ? colors.successBorder
        : 'transparent'
      : micMuted
        ? colors.dangerBorder
        : colors.accentBorder;

  const micColor = !mediaAvailable || micDisconnectedInCall
    ? colors.textMuted
    : isPtt
      ? liveMic && pttHeld
        ? colors.success
        : colors.textSecondary
      : micMuted
        ? colors.danger
        : colors.accent;

  return (
    <View
      accessibilityRole="toolbar"
      accessibilityLabel="Call controls"
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        flexWrap: 'nowrap',
        flexShrink: 0,
        gap: 3,
        padding: 3,
        borderRadius: radius.full,
        backgroundColor: colors.surfaceRaised,
        borderWidth: 1,
        borderColor: colors.border,
      }}
    >
      {showModeAndInfo && onToggleMode ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={
            isPtt ? 'Push-to-talk mode (switch to open mic)' : 'Open mic mode (switch to push-to-talk)'
          }
          accessibilityState={{ selected: isPtt, disabled: !isActive }}
          disabled={!isActive}
          hitSlop={6}
          onPress={onToggleMode}
          {...webTitleProp(
            !mediaAvailable
              ? isPtt
                ? "PTT preference · audio isn't available yet"
                : "Open mic preference · audio isn't available yet"
              : isPtt
                ? 'PTT · Switch to Open'
                : 'Open · Switch to PTT',
          )}
          style={({ pressed }) => ({
            width: btnSize,
            height: btnSize,
            borderRadius: radius.full,
            alignItems: 'center',
            justifyContent: 'center',
            backgroundColor: isPtt ? colors.neutralSoft : 'transparent',
            borderWidth: 1,
            borderColor: isPtt ? colors.neutralBorder : 'transparent',
            opacity: !isActive ? 0.36 : pressed ? 0.72 : 1,
          })}
        >
          <Icon
            name={isPtt ? 'ptt' : 'waveform'}
            size={iconSize}
            color={isPtt ? colors.text : colors.textSecondary}
          />
        </Pressable>
      ) : null}

      <Pressable
        accessibilityRole="button"
        accessibilityLabel={micLabel}
        accessibilityState={{
          selected: isPtt ? liveMic && pttHeld : micMuted,
          disabled: micDisabled,
        }}
        disabled={micDisabled}
        hitSlop={6}
        onPress={() => {
          if (!isPtt) onToggleMute();
        }}
        onPressIn={() => {
          if (isPtt && liveMic && onPttChange) onPttChange(true);
        }}
        onPressOut={() => {
          if (isPtt && onPttChange) onPttChange(false);
        }}
        {...webTitleProp(micLabel)}
        style={({ pressed }) => ({
          width: btnSize,
          height: btnSize,
          borderRadius: radius.full,
          alignItems: 'center',
          justifyContent: 'center',
          backgroundColor: micBg,
          borderWidth: 1,
          borderColor: micBorder,
          opacity: micDisabled ? 0.42 : pressed ? 0.72 : 1,
        })}
      >
        <Icon
          name={micActive ? 'mic' : 'mic-off'}
          size={iconSize}
          color={micColor}
        />
      </Pressable>

      {showModeAndInfo ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={
            hasActiveSpeaker
              ? 'Cut off speaking agent (awaits voice worker playback control)'
              : 'No agent speaking'
          }
          accessibilityState={{ disabled: true }}
          disabled
          hitSlop={6}
          {...webTitleProp('Cut off speaker (arrives with Voice 2b)')}
          style={{
            width: btnSize,
            height: btnSize,
            borderRadius: radius.full,
            alignItems: 'center',
            justifyContent: 'center',
            backgroundColor: hasActiveSpeaker ? colors.warningSoft : 'transparent',
            borderWidth: 1,
            borderColor: hasActiveSpeaker ? colors.warningBorder : 'transparent',
            opacity: 0.38,
          }}
        >
          <Icon
            name="stop-square"
            size={iconSize}
            color={hasActiveSpeaker ? colors.warning : colors.textSecondary}
          />
        </Pressable>
      ) : null}

      {showModeAndInfo && onToggleDisclosure ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Transcription and external services disclosure"
          accessibilityState={{ expanded: disclosureOpen }}
          hitSlop={6}
          onPress={onToggleDisclosure}
          {...webTitleProp('Transcribed · Services')}
          style={({ pressed }) => ({
            width: btnSize,
            height: btnSize,
            borderRadius: radius.full,
            alignItems: 'center',
            justifyContent: 'center',
            backgroundColor: disclosureOpen ? colors.warningSoft : 'transparent',
            borderWidth: 1,
            borderColor: disclosureOpen ? colors.warningBorder : 'transparent',
            opacity: pressed ? 0.72 : 1,
          })}
        >
          <Icon name="info" size={iconSize} color={colors.warning} />
        </Pressable>
      ) : null}

      {onOpenCall ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Open call screen"
          hitSlop={6}
          onPress={onOpenCall}
          {...webTitleProp('Open call')}
          style={({ pressed }) => ({
            width: btnSize,
            height: btnSize,
            borderRadius: radius.full,
            alignItems: 'center',
            justifyContent: 'center',
            backgroundColor: pressed ? colors.neutralSoft : 'transparent',
            borderWidth: 1,
            borderColor: 'transparent',
          })}
        >
          <Icon name="expand" size={iconSize} color={colors.textSecondary} />
        </Pressable>
      ) : null}

      {onLeave && isActive && inCall ? (
        <>
          <View
            style={{
              width: 1,
              height: compact ? 18 : 20,
              backgroundColor: colors.border,
              marginHorizontal: spacing.xxs,
              flexShrink: 0,
            }}
          />
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Leave call"
            accessibilityState={{ disabled: busy }}
            disabled={busy}
            hitSlop={6}
            onPress={onLeave}
            {...webTitleProp('Leave call')}
            style={({ pressed }) => ({
              width: btnSize,
              height: btnSize,
              borderRadius: radius.full,
              alignItems: 'center',
              justifyContent: 'center',
              backgroundColor: dangerFill,
              opacity: busy ? 0.5 : pressed ? 0.82 : 1,
            })}
          >
            <Icon name="phone-down" size={iconSize} color="#ffffff" />
          </Pressable>
        </>
      ) : null}
    </View>
  );
}
