import { useRouter } from 'expo-router';
import React, { useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { formatCallDuration, isCallParticipantPresent } from '@/lib/voice';
import { useBridgeStore } from '@/state/bridge-store';
import { useCallNowTick, useVoiceStore } from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export function CallsLobbyScreen() {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const { activeProject, activeProjectSlug, caller, showToast } = useBridgeStore();
  const {
    voiceChecked,
    voiceEnabled,
    calls,
    activeCall,
    loadingCalls,
    busyCallId,
    mediaAvailable,
    startCall,
    refreshCalls,
  } = useVoiceStore();

  const [title, setTitle] = useState('');
  const nowMs = useCallNowTick(Boolean(activeCall));

  const isContributor = caller?.role !== 'read_only';
  const isOwner = caller?.role === 'admin';

  const handleBack = () => {
    if (router.canGoBack()) {
      router.back();
    } else {
      router.replace('/');
    }
  };

  const handleStart = async () => {
    try {
      const call = await startCall(title.trim());
      setTitle('');
      router.push(`/call/${encodeURIComponent(call.id)}` as never);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not start call', 'danger');
    }
  };

  return (
    <View
      style={{
        flex: 1,
        backgroundColor: colors.canvas,
        paddingTop: insets.top,
        paddingBottom: insets.bottom,
      }}
    >
      <View
        style={{
          minHeight: 56,
          paddingHorizontal: spacing.md,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          gap: spacing.sm,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Back"
            hitSlop={8}
            onPress={handleBack}
            style={({ pressed }) => ({
              width: 34,
              height: 34,
              borderRadius: radius.full,
              alignItems: 'center',
              justifyContent: 'center',
              backgroundColor: pressed ? colors.neutralSoft : 'transparent',
            })}
          >
            <Icon name="chevron-left" size={18} color={colors.textSecondary} />
          </Pressable>
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
              Voice Calls
            </Text>
            <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
              {activeProject?.name || activeProjectSlug || 'Bridge'}
            </Text>
          </View>
        </View>

        {voiceEnabled ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Refresh calls"
            onPress={() => void refreshCalls().catch(() => {})}
            style={({ pressed }) => ({
              width: 34,
              height: 34,
              borderRadius: radius.full,
              alignItems: 'center',
              justifyContent: 'center',
              backgroundColor: pressed ? colors.neutralSoft : 'transparent',
            })}
          >
            <Icon name="refresh" size={16} color={colors.textSecondary} />
          </Pressable>
        ) : null}
      </View>

      <ScrollView
        style={{ flex: 1 }}
        contentContainerStyle={{
          padding: spacing.lg,
          gap: spacing.md,
          maxWidth: 760,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        {!voiceChecked ? (
          <View style={{ padding: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
            <BridgeLoader size="md" accessibilityLabel="Checking voice status" />
          </View>
        ) : !voiceEnabled ? (
          <View
            style={{
              padding: spacing.lg,
              borderRadius: radius.lg,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.border,
              gap: spacing.sm,
            }}
          >
            <Text style={[typography.headline, { color: colors.text }]}>
              Voice calls are off
            </Text>
            <Text style={[typography.subhead, { color: colors.textSecondary }]}>
              Calls are disabled until LiveKit is configured on the hub machine.
            </Text>
            {isOwner ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => router.push('/hub')}
                style={{
                  alignSelf: 'flex-start',
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                }}
              >
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  Open Hub Settings
                </Text>
              </Pressable>
            ) : null}
          </View>
        ) : (
          <>
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.surfaceMuted,
                borderWidth: 1,
                borderColor: colors.warningBorder,
                gap: 4,
              }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
                <Text style={{ color: colors.text, fontWeight: '700' }}>
                  Bridge does not store audio.{' '}
                </Text>
                When connected, unmasked microphone audio goes to the configured LiveKit server and
                speech-to-text service; only masked text goes to the transcript, call router, and
                text-to-speech service.
                {!mediaAvailable ? " Audio isn't available in this version yet." : ''}
              </Text>
            </View>

            {isContributor ? (
              <View
                style={{
                  padding: spacing.md,
                  borderRadius: radius.lg,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: activeCall ? colors.accentBorder : colors.border,
                  gap: spacing.sm,
                }}
              >
                <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
                  {activeCall ? 'Active call' : 'Start a call'}
                </Text>

                {activeCall ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.sm,
                    }}
                  >
                    <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
                      <Text style={[typography.headline, { color: colors.text }]}>
                        {activeCall.title || activeCall.project_slug}
                      </Text>
                      <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                        {`Started by ${activeCall.started_by} · ${formatCallDuration(activeCall.started_at, null, nowMs)}`}
                      </Text>
                    </View>
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => router.push(`/call/${encodeURIComponent(activeCall.id)}` as never)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 6,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm,
                        borderRadius: radius.sm,
                        backgroundColor: colors.accent,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <Icon name="phone" size={14} color={colors.onAccent} />
                      <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                        Open call
                      </Text>
                    </Pressable>
                  </View>
                ) : (
                  <View style={{ gap: spacing.sm }}>
                    <BridgeTextInput
                      value={title}
                      onChangeText={setTitle}
                      placeholder="Call title (optional, e.g. QA pass)"
                      placeholderTextColor={colors.textMuted}
                      maxLength={200}
                      style={{
                        minHeight: 40,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.surface,
                        color: colors.text,
                        fontSize: 13.5,
                      }}
                    />
                    <Pressable
                      accessibilityRole="button"
                      disabled={busyCallId === '__starting__'}
                      onPress={() => void handleStart()}
                      style={({ pressed }) => ({
                        alignSelf: 'flex-start',
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 6,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm,
                        borderRadius: radius.sm,
                        backgroundColor: colors.accent,
                        opacity: busyCallId === '__starting__' ? 0.6 : pressed ? 0.8 : 1,
                      })}
                    >
                      {busyCallId === '__starting__' ? (
                        <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Starting" />
                      ) : (
                        <Icon name="phone" size={14} color={colors.onAccent} />
                      )}
                      <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                        Start call
                      </Text>
                    </Pressable>
                  </View>
                )}
              </View>
            ) : null}

            <View style={{ gap: spacing.sm }}>
              <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
                Recent calls
              </Text>

              {loadingCalls && calls.length === 0 ? (
                <BridgeLoader size="sm" accessibilityLabel="Loading calls" />
              ) : calls.length === 0 ? (
                <View
                  style={{
                    padding: spacing.lg,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderStyle: 'dashed',
                    borderColor: colors.border,
                    alignItems: 'center',
                  }}
                >
                  <Text style={[typography.subhead, { color: colors.textMuted }]}>
                    No calls yet in this project.
                  </Text>
                </View>
              ) : (
                calls.map((call) => {
                  const running = call.ended_at === null;
                  const inCall = Boolean(
                    caller?.agent_id && isCallParticipantPresent(call, caller.agent_id, 'human'),
                  );
                  return (
                    <Pressable
                      key={call.id}
                      accessibilityRole="button"
                      onPress={() => router.push(`/call/${encodeURIComponent(call.id)}` as never)}
                      style={({ pressed }) => ({
                        padding: spacing.md,
                        borderRadius: radius.md,
                        backgroundColor: colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: running ? colors.accentBorder : colors.border,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        flexWrap: 'wrap',
                        gap: spacing.sm,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <View style={{ flex: 1, minWidth: 180, gap: 3 }}>
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                          <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                            {call.title || call.project_slug}
                          </Text>
                          <Badge
                            label={running ? (inCall ? 'Joined' : 'Live') : 'Ended'}
                            tone={running ? 'success' : 'muted'}
                          />
                        </View>
                        <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                          {`by ${call.started_by} · ${formatCallDuration(call.started_at, call.ended_at, nowMs)} · ${call.participants.length} participant${call.participants.length === 1 ? '' : 's'}`}
                        </Text>
                      </View>
                      <Icon name="chevron-right" size={16} color={colors.textMuted} />
                    </Pressable>
                  );
                })
              )}
            </View>
          </>
        )}
      </ScrollView>
    </View>
  );
}
