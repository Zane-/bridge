import React, { useRef } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { isPointerPressEvent } from '@/lib/voice';
import type { VoiceMicMode } from '@/lib/voice-media';
import { radius, spacing, typography, useAppTheme } from '@/theme';

function webTitleProp(title: string): object {
  return Platform.OS === 'web' ? { title } : {};
}

export interface CallBottomDockProps {
  isActive: boolean;
  inCall: boolean;
  isContributor: boolean;
  mediaAvailable: boolean;
  audioConnected: boolean;
  audioConnecting: boolean;
  playbackBlocked: boolean;
  micStarting: boolean;
  micMode: VoiceMicMode;
  micMuted: boolean;
  pttHeld: boolean;
  hasActiveSpeaker: boolean;
  busy: boolean;
  bottomInset?: number;
  onJoin: () => void;
  onConnectAudio: () => void;
  onEnablePlayback: () => void;
  onToggleMode: () => void;
  onToggleMute: () => void;
  onPttChange: (held: boolean) => void;
  onInterrupt: () => void;
  onLeave: () => void;
}

/**
 * Floating thumb-zone call controls dock anchored at the bottom of CallScreen.
 * Keeps top chrome uncluttered while putting mode, mic, cut-off, and leave within thumb reach.
 */
export function CallBottomDock({
  isActive,
  inCall,
  isContributor,
  mediaAvailable,
  audioConnected,
  audioConnecting,
  playbackBlocked,
  micStarting,
  micMode,
  micMuted,
  pttHeld,
  hasActiveSpeaker,
  busy,
  bottomInset = 0,
  onJoin,
  onConnectAudio,
  onEnablePlayback,
  onToggleMode,
  onToggleMute,
  onPttChange,
  onInterrupt,
  onLeave,
}: CallBottomDockProps) {
  const { colors, mode } = useAppTheme();
  const modeButtonRef = useRef<React.ComponentRef<typeof View>>(null);
  const modePointerDownRef = useRef(false);

  if (!isActive) return null;
  if (!inCall && !isContributor) return null;

  const dangerFill = mode === 'dark' ? '#e11d48' : '#be123c';
  const dockShadow =
    Platform.OS === 'web'
      ? { boxShadow: colors.shadowCard }
      : {
          shadowColor: '#000',
          shadowOpacity: mode === 'dark' ? 0.42 : 0.14,
          shadowRadius: 16,
          shadowOffset: { width: 0, height: 6 },
          elevation: 8,
        };

  if (!inCall) {
    return (
      <View
        pointerEvents="box-none"
        style={{
          position: 'absolute',
          left: 0,
          right: 0,
          bottom: 0,
          zIndex: 15,
          paddingHorizontal: spacing.md,
          paddingTop: spacing.xs,
          paddingBottom: Math.max(spacing.md, bottomInset + spacing.xs),
          alignItems: 'center',
        }}
      >
        <View
          accessibilityRole="toolbar"
          accessibilityLabel="Call controls"
          style={[
            {
              flexDirection: 'row',
              alignItems: 'center',
              padding: 6,
              borderRadius: radius.full,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            },
            dockShadow,
          ]}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Join call"
            disabled={busy}
            onPress={onJoin}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 8,
              height: 42,
              paddingHorizontal: spacing.lg,
              borderRadius: radius.full,
              backgroundColor: colors.accent,
              opacity: busy ? 0.6 : pressed ? 0.82 : 1,
            })}
          >
            {busy ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Joining" />
            ) : (
              <Icon name="phone" size={16} color={colors.onAccent} />
            )}
            <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
              Join call
            </Text>
          </Pressable>
        </View>
      </View>
    );
  }

  const isPtt = micMode === 'ptt';
  const liveMic = mediaAvailable && audioConnected;
  const micDisconnected = mediaAvailable && !audioConnected;
  const showMicStarting = liveMic && micStarting && !isPtt;
  const micActive = showMicStarting
    ? false
    : liveMic
      ? isPtt
        ? pttHeld
        : !micMuted
      : !isPtt && !micMuted && !micDisconnected;
  const micDisabled = micDisconnected || showMicStarting;
  const canCutOff = hasActiveSpeaker;

  const micLabel = !mediaAvailable
    ? isPtt
      ? 'Push-to-talk preference'
      : micMuted
        ? 'Unmute preference'
        : 'Mute preference'
    : micDisconnected
      ? 'Connect audio to use microphone'
      : showMicStarting
        ? 'Starting microphone'
        : isPtt
          ? pttHeld
            ? 'Talking (release to stop)'
            : 'Hold to talk (or hold Space)'
          : micMuted
            ? 'Unmute microphone'
            : 'Mute microphone';

  const micBg =
    !mediaAvailable || micDisconnected || showMicStarting
      ? colors.neutralSoft
      : isPtt
        ? liveMic && pttHeld
          ? colors.successSoft
          : colors.surfaceRaised
        : micMuted
          ? colors.dangerSoft
          : colors.accentSoft;

  const micBorder =
    !mediaAvailable || micDisconnected || showMicStarting
      ? colors.neutralBorder
      : isPtt
        ? liveMic && pttHeld
          ? colors.successBorder
          : colors.border
        : micMuted
          ? colors.dangerBorder
          : colors.accentBorder;

  const micColor =
    !mediaAvailable || micDisconnected || showMicStarting
      ? colors.textMuted
      : isPtt
        ? liveMic && pttHeld
          ? colors.success
          : colors.textSecondary
        : micMuted
          ? colors.danger
          : colors.accent;

  const needsConnectAction = mediaAvailable && !audioConnected && !audioConnecting;

  return (
    <View
      pointerEvents="box-none"
      style={{
        position: 'absolute',
        left: 0,
        right: 0,
        bottom: 0,
        zIndex: 15,
        paddingHorizontal: spacing.md,
        paddingTop: spacing.xs,
        paddingBottom: Math.max(spacing.md, bottomInset + spacing.xs),
        alignItems: 'center',
      }}
    >
      <View
        accessibilityRole="toolbar"
        accessibilityLabel="Call controls"
        style={[
          {
            flexDirection: 'row',
            alignItems: 'center',
            gap: 8,
            paddingHorizontal: 10,
            paddingVertical: 7,
            borderRadius: radius.full,
            backgroundColor: colors.surface,
            borderWidth: 1,
            borderColor: colors.border,
          },
          dockShadow,
        ]}
      >
        {needsConnectAction ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Connect audio"
            disabled={busy}
            onPress={onConnectAudio}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              height: 40,
              paddingHorizontal: spacing.md,
              borderRadius: radius.full,
              backgroundColor: colors.accent,
              opacity: busy ? 0.6 : pressed ? 0.82 : 1,
            })}
          >
            {busy ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Connecting" />
            ) : (
              <Icon name="phone" size={15} color={colors.onAccent} />
            )}
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              Connect audio
            </Text>
          </Pressable>
        ) : playbackBlocked ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Enable audio"
            onPress={onEnablePlayback}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              height: 40,
              paddingHorizontal: spacing.md,
              borderRadius: radius.full,
              backgroundColor: colors.accent,
              opacity: pressed ? 0.82 : 1,
            })}
          >
            <Icon name="waveform" size={15} color={colors.onAccent} />
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              Enable audio
            </Text>
          </Pressable>
        ) : (
          <>
            {/* Open / PTT Mode Pill */}
            <Pressable
              ref={modeButtonRef}
              accessibilityRole="button"
              accessibilityLabel={
                isPtt
                  ? 'Push-to-talk mode (switch to open mic)'
                  : 'Open mic mode (switch to push-to-talk)'
              }
              accessibilityState={{ selected: isPtt }}
              hitSlop={4}
              onPressIn={(event) => {
                if (Platform.OS === 'web') {
                  const native = event?.nativeEvent as
                    | { detail?: unknown; type?: unknown }
                    | undefined;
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
              {...webTitleProp(isPtt ? 'PTT · Switch to Open' : 'Open · Switch to PTT')}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                height: 40,
                paddingHorizontal: 12,
                borderRadius: radius.full,
                backgroundColor: isPtt ? colors.accentSoft : colors.surfaceRaised,
                borderWidth: 1,
                borderColor: isPtt ? colors.accentBorder : colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Icon
                name={isPtt ? 'ptt' : 'waveform'}
                size={15}
                color={isPtt ? colors.accent : colors.textSecondary}
              />
              <Text
                style={[
                  typography.caption,
                  {
                    color: isPtt ? colors.accent : colors.textSecondary,
                    fontWeight: '600',
                  },
                ]}
              >
                {isPtt ? 'PTT' : 'Open'}
              </Text>
            </Pressable>

            {/* Primary Mic Button */}
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={micLabel}
              accessibilityState={{
                selected: isPtt ? liveMic && pttHeld : micMuted,
                disabled: micDisabled,
              }}
              disabled={micDisabled}
              hitSlop={4}
              onPress={() => {
                if (!isPtt) onToggleMute();
              }}
              onPressIn={() => {
                if (isPtt && liveMic) onPttChange(true);
              }}
              onPressOut={() => {
                if (isPtt) onPttChange(false);
              }}
              {...webTitleProp(micLabel)}
              style={({ pressed }) => ({
                width: 44,
                height: 44,
                borderRadius: radius.full,
                alignItems: 'center',
                justifyContent: 'center',
                backgroundColor: micBg,
                borderWidth: 1,
                borderColor: micBorder,
                opacity: micDisabled ? 0.45 : pressed ? 0.78 : 1,
              })}
            >
              {audioConnecting || showMicStarting ? (
                <BridgeLoader size="xs" accessibilityLabel="Connecting audio" />
              ) : (
                <Icon name={micActive ? 'mic' : 'mic-off'} size={19} color={micColor} />
              )}
            </Pressable>
          </>
        )}

        {/* Cut Off Speaking Agent */}
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={hasActiveSpeaker ? 'Cut off speaking agent' : 'No agent speaking'}
          accessibilityState={{ disabled: !canCutOff }}
          disabled={!canCutOff}
          onPress={onInterrupt}
          hitSlop={4}
          {...webTitleProp(canCutOff ? 'Cut off speaker' : 'No agent speaking')}
          style={({ pressed }) => ({
            width: 40,
            height: 40,
            borderRadius: radius.full,
            alignItems: 'center',
            justifyContent: 'center',
            backgroundColor: hasActiveSpeaker ? colors.warningSoft : colors.surfaceRaised,
            borderWidth: 1,
            borderColor: hasActiveSpeaker ? colors.warningBorder : colors.border,
            opacity: !canCutOff ? 0.38 : pressed ? 0.78 : 1,
          })}
        >
          <Icon
            name="stop-square"
            size={15}
            color={hasActiveSpeaker ? colors.warning : colors.textSecondary}
          />
        </Pressable>

        {/* Leave Call Pill */}
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Leave call"
          accessibilityState={{ disabled: busy }}
          disabled={busy}
          hitSlop={4}
          onPress={onLeave}
          {...webTitleProp('Leave call')}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            height: 40,
            paddingHorizontal: 14,
            borderRadius: radius.full,
            backgroundColor: dangerFill,
            opacity: busy ? 0.5 : pressed ? 0.82 : 1,
          })}
        >
          <Icon name="phone-down" size={15} color="#ffffff" />
          <Text style={[typography.caption, { color: '#ffffff', fontWeight: '700' }]}>Leave</Text>
        </Pressable>
      </View>
    </View>
  );
}
