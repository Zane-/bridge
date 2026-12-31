import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { CallControlsCapsule } from '@/components/voice/call-controls-capsule';
import { CallDisclosureBanner } from '@/components/voice/call-disclosure-banner';
import { CallOverviewTab } from '@/components/voice/call-overview-tab';
import { CallParticipantsTab } from '@/components/voice/call-participants-tab';
import {
  CallProposalsTab,
  type ProposalDraftSeed,
} from '@/components/voice/call-proposals-tab';
import { ShareScreenshotBar } from '@/components/voice/call-screenshots';
import { CallSummaryCard } from '@/components/voice/call-summary-card';
import { CallTranscriptTab } from '@/components/voice/call-transcript-tab';
import {
  countOpenProposals,
  formatCallDuration,
  formatUtteranceOffset,
  getActiveSpeakerLine,
  getCallHealthSummary,
  getCallSummaryState,
  getSharedScreenshotIds,
  isCallParticipantPresent,
} from '@/lib/voice';
import { useBridgeStore } from '@/state/bridge-store';
import {
  useCallNowTick,
  useVoiceCaptions,
  useVoiceStore,
} from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { CallLine } from '@/types/bridge';

type CallTabKey = 'call' | 'transcript' | 'proposals' | 'participants';

export function CallScreen({ callId }: { callId: string }) {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const router = useRouter();
  const { caller, showToast } = useBridgeStore();
  const {
    voiceChecked,
    voiceEnabled,
    callsById,
    proposalsByCallId,
    busyCallId,
    mediaAvailable,
    mediaUnavailableReason,
    audioCallId,
    audioConnected,
    audioConnecting,
    audioReconnecting,
    audioMuted,
    audioMicStarting,
    audioCanPlayback,
    audioError,
    micMode,
    micMuted,
    pttHeld,
    disclosureOpen,
    setMicMode,
    toggleMicMuted,
    setPttHeld,
    setDisclosureOpen,
    connectAudio,
    resumeAudioPlayback,
    retryMicrophone,
    clearAudioError,
    registerOpenCall,
    loadCallBundle,
    joinCall,
    leaveCall,
    endCall,
    interruptCall,
  } = useVoiceStore();
  const { lines, updatedAtByKey, activeAudioSpeakers } = useVoiceCaptions(callId);

  const [activeTab, setActiveTab] = useState<CallTabKey>('call');
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [draftSeed, setDraftSeed] = useState<ProposalDraftSeed | null>(null);
  const [confirmEnd, setConfirmEnd] = useState(false);

  const call = callsById[callId] ?? null;
  const proposals = proposalsByCallId[callId] ?? [];
  const isActive = Boolean(call && call.ended_at === null);
  // An ended call still needs the clock while its summary may yet be written.
  const awaitingSummary = call ? getCallSummaryState(call, Date.now()) === 'pending' : false;
  const nowMs = useCallNowTick(isActive || awaitingSummary);

  const isNarrow = width < 460;
  const isDesktopMeta = width >= 640;

  useEffect(() => registerOpenCall(callId), [callId, registerOpenCall]);

  useEffect(() => {
    let cancelled = false;
    if (!callId) {
      setLoading(false);
      setLoadError('Missing call ID');
      return undefined;
    }
    if (!voiceChecked) return undefined;
    if (!voiceEnabled) {
      setLoading(false);
      return undefined;
    }
    setLoading(true);
    setLoadError(null);
    void loadCallBundle(callId)
      .catch((err) => {
        if (!cancelled) {
          setLoadError(err instanceof Error ? err.message : 'Could not load call');
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [callId, loadCallBundle, voiceChecked, voiceEnabled]);

  const activeSpeaker = useMemo(
    () => getActiveSpeakerLine(lines, updatedAtByKey, nowMs),
    [lines, nowMs, updatedAtByKey],
  );
  const openProposalCount = useMemo(() => countOpenProposals(proposals), [proposals]);
  const sharedScreenshots = useMemo(() => getSharedScreenshotIds(lines), [lines]);
  const health = useMemo(() => getCallHealthSummary(call), [call]);
  const participantCount = useMemo(
    () => (call ? call.participants.filter((p) => p.left_at === null).length : 0),
    [call],
  );

  const isContributor = caller?.role !== 'read_only';
  const isOwner = caller?.role === 'admin';
  const inCall = Boolean(
    call && caller?.agent_id && isCallParticipantPresent(call, caller.agent_id, 'human'),
  );
  const audioOnThisCall = Boolean(call && audioCallId === call.id && audioConnected);
  const audioConnectingThisCall = Boolean(call && audioCallId === call.id && audioConnecting);
  const audioReconnectingThisCall = Boolean(call && audioCallId === call.id && audioReconnecting);
  const effectiveMicMuted = audioOnThisCall && micMode === 'open' ? audioMuted : micMuted;
  const micStartingThisCall = audioOnThisCall && audioMicStarting;
  const playbackBlocked = audioOnThisCall && !audioCanPlayback;
  const visibleAudioError =
    audioError && (audioCallId === null || audioCallId === call?.id) ? audioError : null;
  const canPropose = Boolean(isActive && isContributor && inCall);
  const canEndCall = Boolean(
    call &&
      isActive &&
      isContributor &&
      (inCall || isOwner || call.started_by.toLowerCase() === caller?.agent_id?.toLowerCase()),
  );

  const handleBack = () => {
    if (router.canGoBack()) {
      router.back();
    } else {
      router.replace('/call' as never);
    }
  };

  const handleJoin = async () => {
    if (!call) return;
    try {
      await joinCall(call.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not join call', 'danger');
    }
  };

  const handleConnectAudio = async () => {
    if (!call) return;
    try {
      await connectAudio(call.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not connect call audio', 'danger');
    }
  };

  const handleLeave = async () => {
    if (!call) return;
    try {
      await leaveCall(call.id);
      showToast('Left call — undecided proposals stay available', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not leave call', 'danger');
    }
  };

  const handleInterrupt = async () => {
    if (!call) return;
    try {
      await interruptCall(call.id);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not cut off the agent', 'danger');
    }
  };

  const handleEnd = async () => {
    if (!call) return;
    try {
      await endCall(call.id);
      setConfirmEnd(false);
      showToast('Call ended — saved transcript and proposals stay viewable', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not end call', 'danger');
    }
  };

  const handleProposeTask = useCallback(() => {
    setDraftSeed({ kind: 'task', title: '', description: '', nonce: Date.now() });
    setActiveTab('proposals');
  }, []);

  const handleProposeFromLine = useCallback((line: CallLine) => {
    const time = formatUtteranceOffset(line.started_at_ms);
    setDraftSeed({
      kind: 'task',
      description: `From ${line.speaker} (${time}): "${line.text}"`,
      screenshots: line.attachment_id ? [line.attachment_id] : [],
      nonce: Date.now(),
    });
    setActiveTab('proposals');
  }, []);

  const clearDraftSeed = useCallback(() => {
    setDraftSeed(null);
  }, []);

  if (!voiceChecked || (loading && !call)) {
    return (
      <View
        style={{
          flex: 1,
          backgroundColor: colors.canvas,
          alignItems: 'center',
          justifyContent: 'center',
          paddingTop: insets.top,
          gap: spacing.sm,
        }}
      >
        <BridgeLoader size="md" accessibilityLabel="Loading call" />
        <Text style={[typography.caption, { color: colors.textMuted }]}>Loading call…</Text>
      </View>
    );
  }

  if (!voiceEnabled) {
    return (
      <View
        style={{
          flex: 1,
          backgroundColor: colors.canvas,
          paddingTop: insets.top,
          paddingHorizontal: spacing.lg,
          justifyContent: 'center',
          alignItems: 'center',
          gap: spacing.md,
        }}
      >
        <Icon name="broadcast" size={28} color={colors.textMuted} />
        <Text style={[typography.title, { color: colors.text, textAlign: 'center' }]}>
          Voice calls are off
        </Text>
        <Text
          style={[
            typography.subhead,
            { color: colors.textMuted, textAlign: 'center', maxWidth: 420 },
          ]}
        >
          Configure LiveKit on the hub machine to turn voice calls on.
        </Text>
        <View style={{ flexDirection: 'row', gap: spacing.sm }}>
          <Pressable
            accessibilityRole="button"
            onPress={handleBack}
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm,
              borderRadius: radius.md,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surface,
            }}
          >
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
              Back
            </Text>
          </Pressable>
          {isOwner ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => router.push('/hub')}
              style={{
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.md,
                backgroundColor: colors.accent,
              }}
            >
              <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '600' }]}>
                Voice Settings
              </Text>
            </Pressable>
          ) : null}
        </View>
      </View>
    );
  }

  if (loadError && !call) {
    return (
      <View
        style={{
          flex: 1,
          backgroundColor: colors.canvas,
          paddingTop: insets.top,
          paddingHorizontal: spacing.lg,
          justifyContent: 'center',
          alignItems: 'center',
          gap: spacing.md,
        }}
      >
        <Icon name="alert" size={26} color={colors.danger} />
        <Text style={[typography.headline, { color: colors.text, textAlign: 'center' }]}>
          Could not open call
        </Text>
        <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
          {loadError}
        </Text>
        <Pressable
          accessibilityRole="button"
          onPress={handleBack}
          style={{
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm,
            borderRadius: radius.md,
            borderWidth: 1,
            borderColor: colors.border,
            backgroundColor: colors.surface,
          }}
        >
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>Back</Text>
        </Pressable>
      </View>
    );
  }

  if (!call) return null;

  const duration = formatCallDuration(call.started_at, call.ended_at, nowMs);
  const modeLabel = !isActive
    ? `${duration} · Ended`
    : !mediaAvailable
      ? `${duration} · ${micMode === 'ptt' ? 'PTT' : 'Open'}`
      : inCall && audioConnectingThisCall
        ? `${duration} · Connecting`
        : inCall && audioReconnectingThisCall
          ? `${duration} · Reconnecting`
          : inCall && !audioOnThisCall
            ? `${duration} · No audio`
            : micMode === 'ptt'
              ? pttHeld
                ? `${duration} · Talking`
                : `${duration} · PTT`
              : micStartingThisCall
                ? `${duration} · Starting mic`
                : effectiveMicMuted
                  ? `${duration} · Muted`
                  : `${duration} · Open`;

  const dotColor = !isActive
    ? colors.textMuted
    : health?.anyDown
      ? colors.warning
      : colors.success;

  const tabs: { key: CallTabKey; label: string; count: number; tone: 'neutral' | 'accent' | 'warning' }[] = [
    { key: 'call', label: 'Call', count: 0, tone: 'accent' },
    { key: 'transcript', label: 'Transcript', count: lines.length, tone: 'neutral' },
    {
      key: 'proposals',
      label: 'Proposals',
      count: openProposalCount,
      tone: openProposalCount > 0 ? 'warning' : 'neutral',
    },
    { key: 'participants', label: 'Participants', count: participantCount, tone: 'neutral' },
  ];

  return (
    <View
      style={{
        flex: 1,
        backgroundColor: colors.canvas,
        paddingTop: insets.top,
        paddingBottom: insets.bottom,
      }}
    >
      {/* Pinned top chrome: never scrolls away */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          zIndex: 20,
        }}
      >
        {/* Top bar with title + single-line glyph capsule */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'nowrap',
            gap: isNarrow ? 6 : spacing.sm + 2,
            paddingHorizontal: isNarrow ? 10 : spacing.md + 2,
            paddingVertical: isNarrow ? 8 : 9,
            minHeight: isNarrow ? 52 : 56,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: isNarrow ? 6 : spacing.sm,
              flex: 1,
              minWidth: 0,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Back from call"
              hitSlop={8}
              onPress={handleBack}
              style={({ pressed }) => ({
                width: 28,
                height: 28,
                borderRadius: radius.full,
                alignItems: 'center',
                justifyContent: 'center',
                backgroundColor: pressed ? colors.neutralSoft : 'transparent',
                flexShrink: 0,
              })}
            >
              <Icon name="chevron-left" size={18} color={colors.textSecondary} />
            </Pressable>

            <View
              style={{
                width: 8,
                height: 8,
                borderRadius: 4,
                backgroundColor: dotColor,
                flexShrink: 0,
              }}
            />

            <View style={{ flex: 1, minWidth: 0 }}>
              <View
                style={{
                  flexDirection: isNarrow ? 'column' : 'row',
                  alignItems: isNarrow ? 'flex-start' : 'baseline',
                  gap: isNarrow ? 0 : 7,
                  minWidth: 0,
                }}
              >
                <Text
                  numberOfLines={1}
                  style={[
                    typography.subhead,
                    {
                      color: colors.text,
                      fontWeight: '700',
                      fontSize: isNarrow ? 13.5 : 14.5,
                      flexShrink: 1,
                    },
                  ]}
                >
                  {call.title || call.project_slug}
                </Text>
                <Text
                  numberOfLines={1}
                  style={[
                    typography.mono,
                    typography.tabular,
                    {
                      color: colors.textMuted,
                      fontSize: isNarrow ? 10.5 : 12,
                      flexShrink: 0,
                    },
                  ]}
                >
                  {modeLabel}
                </Text>
                {isDesktopMeta ? (
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.caption,
                      { color: colors.textMuted, flexShrink: 1 },
                    ]}
                  >
                    {`· Transcribed · Read-only agents`}
                  </Text>
                ) : null}
              </View>
            </View>
          </View>

          <CallControlsCapsule
            isActive={isActive}
            inCall={inCall}
            mediaAvailable={mediaAvailable}
            audioConnected={audioOnThisCall}
            micStarting={micStartingThisCall}
            micMode={micMode}
            micMuted={effectiveMicMuted}
            pttHeld={pttHeld}
            hasActiveSpeaker={Boolean(call.speaking) || activeSpeaker?.kind === 'agent'}
            disclosureOpen={disclosureOpen}
            busy={busyCallId === call.id}
            onToggleMode={() => setMicMode(micMode === 'open' ? 'ptt' : 'open')}
            onToggleMute={toggleMicMuted}
            onPttChange={setPttHeld}
            onToggleDisclosure={() => setDisclosureOpen(!disclosureOpen)}
            onLeave={() => void handleLeave()}
            onInterrupt={() => void handleInterrupt()}
          />
        </View>

        {/* Disclosure banner: open by default so everyone sees transcription + services */}
        {disclosureOpen ? (
          <CallDisclosureBanner call={call} mediaAvailable={mediaAvailable} />
        ) : (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Show transcription and external services disclosure"
            onPress={() => setDisclosureOpen(true)}
            style={{
              paddingHorizontal: spacing.md,
              paddingBottom: 6,
            }}
          >
            <Text style={[typography.caption, { color: colors.warning, fontSize: 11 }]}>
              Transcribed · No audio stored · Tap for external services
            </Text>
          </Pressable>
        )}

        {/* Service health warning when worker / STT / TTS is down */}
        {health?.anyDown ? (
          <View
            style={{
              marginHorizontal: spacing.md,
              marginBottom: spacing.xs + 2,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 5,
              borderRadius: radius.sm,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
            }}
          >
            <Icon name="alert" size={13} color={colors.warning} />
            <Text style={[typography.caption, { color: colors.warning, fontWeight: '600', flex: 1 }]}>
              {`${health.label} — live captions or agent speech may be unavailable.`}
            </Text>
          </View>
        ) : null}

        {/* 4-tab bar matching Mockup v4 */}
        <View
          accessibilityRole="tablist"
          accessibilityLabel="Call sections"
          style={{
            flexDirection: 'row',
            paddingHorizontal: isNarrow ? 6 : spacing.sm + 2,
            gap: isNarrow ? 2 : 4,
            justifyContent: 'space-between',
          }}
        >
          {tabs.map((tab) => {
            const active = activeTab === tab.key;
            const badgeBg =
              tab.tone === 'warning'
                ? colors.warningSoft
                : tab.tone === 'accent'
                  ? colors.accentSoft
                  : colors.neutralSoft;
            const badgeBorder =
              tab.tone === 'warning'
                ? colors.warningBorder
                : tab.tone === 'accent'
                  ? colors.accentBorder
                  : colors.neutralBorder;
            const badgeColor =
              tab.tone === 'warning'
                ? colors.warning
                : tab.tone === 'accent'
                  ? colors.accent
                  : colors.textSecondary;

            return (
              <Pressable
                key={tab.key}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                accessibilityLabel={tab.count > 0 ? `${tab.label}, ${tab.count}` : tab.label}
                onPress={() => setActiveTab(tab.key)}
                style={{
                  flex: isNarrow ? undefined : 1,
                  minHeight: 40,
                  paddingHorizontal: isNarrow ? 4 : 6,
                  paddingVertical: 8,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: isNarrow ? 3 : 6,
                  borderBottomWidth: 2,
                  borderBottomColor: active ? colors.accent : 'transparent',
                }}
              >
                <Text
                  numberOfLines={1}
                  style={[
                    typography.caption,
                    {
                      color: active ? colors.accent : colors.textMuted,
                      fontWeight: '600',
                      fontSize: isNarrow ? 11 : 13,
                    },
                  ]}
                >
                  {tab.label}
                </Text>
                {tab.count > 0 || tab.key !== 'call' ? (
                  <View
                    style={{
                      minWidth: isNarrow ? 15 : 18,
                      height: isNarrow ? 15 : 18,
                      paddingHorizontal: isNarrow ? 4 : 5,
                      borderRadius: radius.full,
                      backgroundColor: badgeBg,
                      borderWidth: 1,
                      borderColor: badgeBorder,
                      alignItems: 'center',
                      justifyContent: 'center',
                    }}
                  >
                    <Text
                      style={[
                        typography.tabular,
                        {
                          color: badgeColor,
                          fontSize: isNarrow ? 10 : 11,
                          fontWeight: '700',
                        },
                      ]}
                    >
                      {tab.count}
                    </Text>
                  </View>
                ) : null}
              </Pressable>
            );
          })}
        </View>
      </View>

      {/* Scrollable content body */}
      <ScrollView
        style={{ flex: 1 }}
        contentContainerStyle={{
          padding: isNarrow ? spacing.md - 4 : spacing.lg,
          gap: spacing.md,
          maxWidth: 960,
          width: '100%',
          alignSelf: 'center',
        }}
      >
        {/* Join banner when viewing a live call without being joined */}
        {isActive && !inCall && isContributor ? (
          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm + 2,
              borderRadius: radius.md,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                You aren&apos;t in this call yet
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {mediaAvailable
                  ? 'Echo cancellation and noise suppression start on by default.'
                  : "Joins the call so you can propose tasks. Audio isn't available in this version yet."}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              disabled={busyCallId === call.id}
              onPress={() => void handleJoin()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: busyCallId === call.id ? 0.6 : pressed ? 0.8 : 1,
              })}
            >
              {busyCallId === call.id ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Joining" />
              ) : (
                <Icon name="phone" size={14} color={colors.onAccent} />
              )}
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Join call
              </Text>
            </Pressable>
          </View>
        ) : null}

        {/* Live audio status banners when joined in a browser build with real LiveKit */}
        {isActive && inCall && mediaAvailable && audioConnectingThisCall ? (
          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm + 1,
              borderRadius: radius.md,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
            }}
          >
            <BridgeLoader size="xs" accessibilityLabel="Connecting audio" />
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
              Connecting call audio with echo cancellation and noise suppression…
            </Text>
          </View>
        ) : null}

        {isActive && inCall && mediaAvailable && !audioOnThisCall && !audioConnectingThisCall ? (
          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm + 2,
              borderRadius: radius.md,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Audio isn&apos;t connected in this browser tab
              </Text>
              <Text style={[typography.caption, { color: colors.textSecondary }]}>
                {visibleAudioError ||
                  'Connect audio to speak and listen. Echo cancellation and noise suppression turn on by default.'}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              disabled={busyCallId === call.id}
              onPress={() => void handleConnectAudio()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: busyCallId === call.id ? 0.6 : pressed ? 0.8 : 1,
              })}
            >
              {busyCallId === call.id ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Connecting" />
              ) : (
                <Icon name="phone" size={14} color={colors.onAccent} />
              )}
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Connect audio
              </Text>
            </Pressable>
          </View>
        ) : null}

        {isActive && playbackBlocked ? (
          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm + 2,
              borderRadius: radius.md,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Call audio playback is paused by the browser
              </Text>
              <Text style={[typography.caption, { color: colors.textSecondary }]}>
                Tap Enable audio to hear other people and agents in this call.
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              onPress={() => void resumeAudioPlayback()}
              style={({ pressed }) => ({
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                Enable audio
              </Text>
            </Pressable>
          </View>
        ) : null}

        {isActive && audioOnThisCall && visibleAudioError ? (
          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm + 1,
              borderRadius: radius.md,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <Text style={[typography.caption, { color: colors.warning, fontWeight: '600', flex: 1, minWidth: 180 }]}>
              {visibleAudioError}
            </Text>
            <View style={{ flexDirection: 'row', gap: spacing.xs }}>
              <Pressable
                accessibilityRole="button"
                onPress={() => void retryMicrophone()}
                style={({ pressed }) => ({
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 5,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surface,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                  Retry mic
                </Text>
              </Pressable>
              <Pressable
                accessibilityRole="button"
                onPress={clearAudioError}
                style={({ pressed }) => ({
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 5,
                  borderRadius: radius.sm,
                  backgroundColor: 'transparent',
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  Dismiss
                </Text>
              </Pressable>
            </View>
          </View>
        ) : null}

        {canPropose ? <ShareScreenshotBar call={call} /> : null}

        {activeTab === 'call' ? (
          <CallSummaryCard
            call={call}
            nowMs={nowMs}
            openProposalCount={openProposalCount}
            onReviewProposals={() => setActiveTab('proposals')}
          />
        ) : null}

        {activeTab === 'call' ? (
          <CallOverviewTab
            call={call}
            lines={lines}
            activeSpeaker={activeSpeaker}
            activeAudioSpeakers={activeAudioSpeakers}
            mediaAvailable={mediaAvailable}
            mediaUnavailableReason={mediaUnavailableReason}
            audioConnected={audioOnThisCall}
            canPropose={canPropose}
            onProposeTask={handleProposeTask}
            onOpenTranscript={() => setActiveTab('transcript')}
          />
        ) : null}

        {activeTab === 'transcript' ? (
          <CallTranscriptTab
            lines={lines}
            canPropose={canPropose}
            onProposeFromLine={handleProposeFromLine}
          />
        ) : null}

        {activeTab === 'proposals' ? (
          <CallProposalsTab
            call={call}
            proposals={proposals}
            draftSeed={draftSeed}
            onClearDraftSeed={clearDraftSeed}
            sharedScreenshots={sharedScreenshots}
          />
        ) : null}

        {activeTab === 'participants' ? (
          <>
            <CallParticipantsTab
              call={call}
              activeSpeaker={activeSpeaker}
              activeAudioSpeakers={activeAudioSpeakers}
            />

            {canEndCall ? (
              <View
                style={{
                  padding: spacing.md,
                  borderRadius: radius.lg,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.sm,
                }}
              >
                <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    End call for everyone
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Closes the room. Saved transcript and undecided proposals remain viewable.
                  </Text>
                </View>

                {confirmEnd ? (
                  <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => setConfirmEnd(false)}
                      style={{
                        paddingHorizontal: spacing.md,
                        paddingVertical: 7,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.surface,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                        Cancel
                      </Text>
                    </Pressable>
                    <Pressable
                      accessibilityRole="button"
                      disabled={busyCallId === call.id}
                      onPress={() => void handleEnd()}
                      style={{
                        paddingHorizontal: spacing.md,
                        paddingVertical: 7,
                        borderRadius: radius.sm,
                        backgroundColor: colors.dangerSoft,
                        borderWidth: 1,
                        borderColor: colors.dangerBorder,
                        opacity: busyCallId === call.id ? 0.55 : 1,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                        Confirm end
                      </Text>
                    </Pressable>
                  </View>
                ) : (
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => setConfirmEnd(true)}
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.md,
                      paddingVertical: 7,
                      borderRadius: radius.sm,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                      End call
                    </Text>
                  </Pressable>
                )}
              </View>
            ) : null}
          </>
        ) : null}

        {!isActive ? (
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, paddingTop: spacing.xs }}>
            <Badge
              label={`Ended by ${call.ended_by || 'participant'}`}
              tone="muted"
            />
          </View>
        ) : null}
      </ScrollView>
    </View>
  );
}
