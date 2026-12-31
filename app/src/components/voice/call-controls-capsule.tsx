import React, { useRef } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import { isPointerPressEvent } from '@/lib/voice';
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
  micStarting?: boolean;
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
  onInterrupt?: () => void;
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
  micStarting = false,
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
  onInterrupt,
}: CallControlsCapsuleProps) {
  // Only someone in the call may cut an agent off.
  const canCutOff = hasActiveSpeaker && inCall && onInterrupt !== undefined;
  const { colors, mode } = useAppTheme();
  const modeButtonRef = useRef<React.ComponentRef<typeof View>>(null);
  const modePointerDownRef = useRef(false);
  const btnSize = compact ? 30 : 32;
  const iconSize = compact ? 14 : 16;
  const dangerFill = mode === 'dark' ? '#e11d48' : '#be123c';

  const isPtt = micMode === 'ptt';
  const liveMic = mediaAvailable && inCall && audioConnected;
  const micDisconnectedInCall = mediaAvailable && inCall && !audioConnected;
  const showMicStarting = liveMic && micStarting && !isPtt;
  const micActive = showMicStarting
    ? false
    : liveMic
      ? isPtt
        ? pttHeld
        : !micMuted
      : !isPtt && !micMuted && !micDisconnectedInCall;
  const micDisabled = !isActive || micDisconnectedInCall || showMicStarting;

  const micLabel = !mediaAvailable
    ? isPtt
      ? "Push-to-talk preference (audio isn't available in this version yet)"
      : micMuted
        ? "Unmute preference (audio isn't available in this version yet)"
        : "Mute preference (audio isn't available in this version yet)"
    : micDisconnectedInCall
      ? 'Connect audio to use microphone'
      : showMicStarting
        ? 'Starting microphone (waiting for browser permission)'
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

  const micBg = !mediaAvailable || micDisconnectedInCall || showMicStarting
    ? colors.neutralSoft
    : isPtt
      ? liveMic && pttHeld
        ? colors.successSoft
        : 'transparent'
      : micMuted
        ? colors.dangerSoft
        : colors.accentSoft;

  const micBorder = !mediaAvailable || micDisconnectedInCall || showMicStarting
    ? colors.neutralBorder
    : isPtt
      ? liveMic && pttHeld
        ? colors.successBorder
        : 'transparent'
      : micMuted
        ? colors.dangerBorder
        : colors.accentBorder;

  const micColor = !mediaAvailable || micDisconnectedInCall || showMicStarting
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
          ref={modeButtonRef}
          accessibilityRole="button"
          accessibilityLabel={
            isPtt ? 'Push-to-talk mode (switch to open mic)' : 'Open mic mode (switch to push-to-talk)'
          }
          accessibilityState={{ selected: isPtt, disabled: !isActive }}
          disabled={!isActive}
          hitSlop={6}
          onPressIn={(event) => {
            if (Platform.OS === 'web') {
              const native = event?.nativeEvent as { detail?: unknown; type?: unknown } | undefined;
              modePointerDownRef.current = isPointerPressEvent(false, native);
            }
          }}
          onBlur={() => {
            modePointerDownRef.current = false;
          }}
          onPress={(event) => {
            const fromPointer =
              Platform.OS === 'web' &&
              isPointerPressEvent(
                modePointerDownRef.current,
                event?.nativeEvent as { detail?: unknown; type?: unknown } | undefined,
              );
            modePointerDownRef.current = false;
            onToggleMode();
            if (fromPointer) {
              // Blur after a pointer click so holding Space right after picking PTT talks
              // instead of pressing this button again; keyboard users keep normal focus/activation.
              const el = (modeButtonRef.current ?? event?.currentTarget) as unknown as {
                blur?: () => void;
              } | null;
              el?.blur?.();
              if (typeof requestAnimationFrame === 'function' && typeof document !== 'undefined') {
                requestAnimationFrame(() => {
                  if (el && document.activeElement === (el as unknown as Element)) {
                    el.blur?.();
                  }
                });
              }
            }
          }}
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
          accessibilityLabel={hasActiveSpeaker ? 'Cut off speaking agent' : 'No agent speaking'}
          accessibilityState={{ disabled: !canCutOff }}
          disabled={!canCutOff}
          onPress={onInterrupt}
          hitSlop={6}
          {...webTitleProp(canCutOff ? 'Cut off speaker' : 'No agent you can cut off')}
          style={{
            width: btnSize,
            height: btnSize,
            borderRadius: radius.full,
            alignItems: 'center',
            justifyContent: 'center',
            backgroundColor: hasActiveSpeaker ? colors.warningSoft : 'transparent',
            borderWidth: 1,
            borderColor: hasActiveSpeaker ? colors.warningBorder : 'transparent',
            opacity: canCutOff ? 1 : 0.38,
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
