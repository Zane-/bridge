import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { CallActionsRow } from '@/components/voice/call-actions-row';
import { CallBottomDock } from '@/components/voice/call-bottom-dock';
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
  getCallUsageSummary,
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
  const { colors, mode } = useAppTheme();
  const { width, height } = useWindowDimensions();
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
    setMicMode,
    toggleMicMuted,
    setPttHeld,
    connectAudio,
    resumeAudioPlayback,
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
  const [menuOpen, setMenuOpen] = useState(false);
  const [menuAnchorTop, setMenuAnchorTop] = useState<number>(56);
  const [menuView, setMenuView] = useState<'main' | 'usage' | 'confirm-end'>('main');
  const screenRootRef = useRef<React.ComponentRef<typeof View>>(null);
  const menuTriggerRef = useRef<React.ComponentRef<typeof View>>(null);

  const call = callsById[callId] ?? null;
  const proposals = proposalsByCallId[callId] ?? [];
  const isActive = Boolean(call && call.ended_at === null);
  // An ended call still needs the clock while its summary may yet be written.
  const awaitingSummary = call ? getCallSummaryState(call, Date.now()) === 'pending' : false;
  const nowMs = useCallNowTick(isActive || awaitingSummary);

  const isNarrow = width < 460;

  const closeMenu = useCallback(() => {
    setMenuOpen(false);
    setMenuView('main');
  }, []);

  const openMenu = useCallback(() => {
    setMenuView('main');
    const fallbackTop = insets.top + 56;
    const trigger = menuTriggerRef.current;
    const root = screenRootRef.current;
    if (
      typeof trigger?.measureInWindow === 'function' &&
      typeof root?.measureInWindow === 'function'
    ) {
      trigger.measureInWindow((_bx, by, _bw, bh) => {
        root.measureInWindow((_rx, ry) => {
          if (Number.isFinite(by) && Number.isFinite(bh) && Number.isFinite(ry) && bh > 0) {
            setMenuAnchorTop(Math.max(48, Math.round(by - ry + bh + 6)));
          } else {
            setMenuAnchorTop(fallbackTop);
          }
          setMenuOpen(true);
        });
      });
    } else {
      setMenuAnchorTop(fallbackTop);
      setMenuOpen(true);
    }
  }, [insets.top]);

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
  const usageSummary = useMemo(() => getCallUsageSummary(call?.usage), [call?.usage]);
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
  const canPropose = Boolean(isActive && isContributor && inCall);
  const canEndCall = Boolean(
    call &&
      isActive &&
      isContributor &&
      (inCall || isOwner || call.started_by.toLowerCase() === caller?.agent_id?.toLowerCase()),
  );

  useEffect(() => {
    if (!canEndCall && menuView === 'confirm-end') {
      setMenuView('main');
    }
  }, [canEndCall, menuView]);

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
      closeMenu();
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
              onPress={() => router.push('/hub?section=voice' as never)}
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

  const tabs: {
    key: CallTabKey;
    label: string;
    a11yLabel: string;
    count: number;
    tone: 'neutral' | 'accent' | 'warning';
  }[] = [
    { key: 'call', label: 'Call', a11yLabel: 'Call', count: 0, tone: 'accent' },
    { key: 'transcript', label: 'Transcript', a11yLabel: 'Transcript', count: lines.length, tone: 'neutral' },
    {
      key: 'proposals',
      label: isNarrow ? 'Tasks' : 'Proposals',
      a11yLabel: 'Proposals',
      count: openProposalCount,
      tone: openProposalCount > 0 ? 'warning' : 'neutral',
    },
    {
      key: 'participants',
      label: isNarrow ? 'People' : 'Participants',
      a11yLabel: 'Participants',
      count: participantCount,
      tone: 'neutral',
    },
  ];

  const showBottomDock = isActive && (inCall || isContributor);
  const popoverRight = isNarrow
    ? spacing.sm + 4
    : Math.max(spacing.md + 2, (width - 960) / 2 + spacing.md + 2);
  const popoverMaxWidth = Math.max(200, width - popoverRight * 2);
  const popoverMaxHeight = Math.max(180, height - menuAnchorTop - insets.bottom - spacing.md);
  const popoverShadow =
    Platform.OS === 'web'
      ? { boxShadow: colors.shadowCard }
      : {
          shadowColor: '#000',
          shadowOpacity: mode === 'dark' ? 0.45 : 0.16,
          shadowRadius: 16,
          shadowOffset: { width: 0, height: 8 },
          elevation: 10,
        };

  return (
    <View
      ref={screenRootRef}
      style={{
        flex: 1,
        backgroundColor: colors.canvas,
        paddingTop: insets.top,
        paddingBottom: insets.bottom,
      }}
    >
      {/* Pinned top chrome: clean navigation bar + cohesive segmented tab switcher */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          zIndex: 20,
        }}
      >
        {/* Ultra-clean top bar: Back, live dot, title/timer, and overflow menu */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
            paddingHorizontal: isNarrow ? spacing.sm + 4 : spacing.md + 2,
            paddingTop: isNarrow ? 8 : 10,
            paddingBottom: 6,
            minHeight: 48,
            maxWidth: 960,
            width: '100%',
            alignSelf: 'center',
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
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
                width: 30,
                height: 30,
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

            <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
              <Text
                numberOfLines={1}
                style={[
                  typography.subhead,
                  {
                    color: colors.text,
                    fontWeight: '700',
                    fontSize: isNarrow ? 14.5 : 15.5,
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
                    fontSize: 11.5,
                  },
                ]}
              >
                {isActive && call.agents_can_act ? `${modeLabel} · Agents can act` : modeLabel}
              </Text>
            </View>
          </View>

          <View ref={menuTriggerRef} collapsable={false}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Call options"
              accessibilityState={{ expanded: menuOpen }}
              hitSlop={6}
              onPress={() => (menuOpen ? closeMenu() : openMenu())}
              style={({ pressed }) => ({
                width: 36,
                height: 36,
                borderRadius: radius.full,
                alignItems: 'center',
                justifyContent: 'center',
                backgroundColor: menuOpen ? colors.accentSoft : colors.surfaceRaised,
                borderWidth: 1,
                borderColor: menuOpen ? colors.accentBorder : colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Icon
                name="more"
                size={16}
                color={menuOpen ? colors.accent : colors.textSecondary}
              />
            </Pressable>
          </View>
        </View>

        {/* Cohesive 4-Tab Segmented Switcher matching Activity, Chat, and Item Detail */}
        <View
          style={{
            paddingHorizontal: isNarrow ? spacing.sm + 4 : spacing.md + 2,
            paddingTop: 4,
            paddingBottom: spacing.sm + 2,
            maxWidth: 960,
            width: '100%',
            alignSelf: 'center',
          }}
        >
          <View
            accessibilityRole="tablist"
            accessibilityLabel="Call sections"
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 3,
              padding: 3,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.canvas,
              borderWidth: 1,
              borderColor: colors.border,
            }}
          >
            {tabs.map((tab) => {
              const selected = activeTab === tab.key;
              const badgeBg =
                tab.tone === 'warning'
                  ? colors.warningSoft
                  : selected
                    ? colors.accentSoft
                    : colors.neutralSoft;
              const badgeBorder =
                tab.tone === 'warning'
                  ? colors.warningBorder
                  : selected
                    ? colors.accentBorder
                    : colors.neutralBorder;
              const badgeColor =
                tab.tone === 'warning'
                  ? colors.warning
                  : selected
                    ? colors.accent
                    : colors.textSecondary;

              return (
                <Pressable
                  key={tab.key}
                  accessibilityRole="tab"
                  accessibilityState={{ selected }}
                  accessibilityLabel={
                    tab.count > 0 ? `${tab.a11yLabel}, ${tab.count}` : tab.a11yLabel
                  }
                  onPress={() => setActiveTab(tab.key)}
                  style={({ pressed }) => ({
                    flex: 1,
                    minHeight: 35,
                    paddingHorizontal: isNarrow ? 4 : 8,
                    borderRadius: radius.sm,
                    borderCurve: 'continuous',
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: isNarrow ? 4 : 6,
                    backgroundColor: selected ? colors.accentSoft : 'transparent',
                    borderWidth: 1,
                    borderColor: selected ? colors.accentBorder : 'transparent',
                    opacity: pressed ? 0.78 : 1,
                  })}
                >
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.caption,
                      {
                        color: selected ? colors.accent : colors.textSecondary,
                        fontWeight: selected ? '700' : '600',
                        fontSize: isNarrow ? 12 : 13,
                      },
                    ]}
                  >
                    {tab.label}
                  </Text>
                  {tab.count > 0 || tab.key !== 'call' ? (
                    <View
                      style={{
                        minWidth: 17,
                        height: 17,
                        paddingHorizontal: 4,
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
                            fontSize: 10.5,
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
      </View>

      {/* Scrollable content body */}
      <ScrollView
        style={{ flex: 1 }}
        contentContainerStyle={{
          padding: isNarrow ? spacing.md - 4 : spacing.lg,
          paddingBottom: showBottomDock ? 96 : spacing.xl,
          gap: spacing.md,
          maxWidth: 960,
          width: '100%',
          alignSelf: 'center',
        }}
      >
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
          <CallParticipantsTab
            call={call}
            activeSpeaker={activeSpeaker}
            activeAudioSpeakers={activeAudioSpeakers}
          />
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

      {/* Option B: Floating thumb-zone bottom call controls dock */}
      <CallBottomDock
        isActive={isActive}
        inCall={inCall}
        isContributor={isContributor}
        mediaAvailable={mediaAvailable}
        audioConnected={audioOnThisCall}
        audioConnecting={audioConnectingThisCall}
        playbackBlocked={playbackBlocked}
        micStarting={micStartingThisCall}
        micMode={micMode}
        micMuted={effectiveMicMuted}
        pttHeld={pttHeld}
        hasActiveSpeaker={Boolean(call.speaking) || activeSpeaker?.kind === 'agent'}
        busy={busyCallId === call.id}
        bottomInset={insets.bottom}
        onJoin={() => void handleJoin()}
        onConnectAudio={() => void handleConnectAudio()}
        onEnablePlayback={() => void resumeAudioPlayback()}
        onToggleMode={() => setMicMode(micMode === 'open' ? 'ptt' : 'open')}
        onToggleMute={toggleMicMuted}
        onPttChange={setPttHeld}
        onInterrupt={() => void handleInterrupt()}
        onLeave={() => void handleLeave()}
      />

      {/* Anchored overflow popover rendered below the ⋯ button */}
      {menuOpen ? (
        <View style={[StyleSheet.absoluteFill, { zIndex: 40 }]} pointerEvents="box-none">
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close call options"
            onPress={closeMenu}
            style={StyleSheet.absoluteFill}
          />
          <View
            style={[
              {
                position: 'absolute',
                top: menuAnchorTop,
                right: popoverRight,
                width: Math.min(menuView === 'usage' ? 292 : 252, popoverMaxWidth),
                maxHeight: popoverMaxHeight,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                overflow: 'hidden',
              },
              popoverShadow,
            ]}
          >
            {menuView === 'usage' ? (
              <ScrollView
                bounces={false}
                contentContainerStyle={{ padding: spacing.md, gap: spacing.sm + 2 }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Back to call options"
                    hitSlop={6}
                    onPress={() => setMenuView('main')}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      opacity: pressed ? 0.72 : 1,
                    })}
                  >
                    <Icon name="chevron-left" size={14} color={colors.textSecondary} />
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '700', fontSize: 13.5 }]}>
                      Usage &amp; cost
                    </Text>
                  </Pressable>
                  <Text
                    style={[
                      typography.caption,
                      typography.tabular,
                      { color: colors.textMuted, fontWeight: '600' },
                    ]}
                  >
                    {usageSummary ? 'Estimate' : 'No usage yet'}
                  </Text>
                </View>

                {!usageSummary ? (
                  <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                    {call.ended_at !== null
                      ? 'No usage was recorded for this call.'
                      : 'STT audio, TTS characters, router tokens, and agent turns appear here once recorded.'}
                  </Text>
                ) : (
                  <>
                    <View style={{ gap: 6 }}>
                      {usageSummary.buckets.map((bucket) => (
                        <View
                          key={bucket.key}
                          style={{
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 7,
                            borderRadius: radius.sm,
                            backgroundColor: colors.surface,
                            borderWidth: 1,
                            borderColor: colors.borderSubtle,
                            gap: 2,
                          }}
                        >
                          <View
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              flexWrap: 'wrap',
                              gap: spacing.xs,
                            }}
                          >
                            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                              {bucket.label}
                            </Text>
                            <Text
                              style={[
                                typography.caption,
                                typography.tabular,
                                { color: colors.text, fontWeight: '700' },
                              ]}
                            >
                              {bucket.costLabel}
                            </Text>
                          </View>
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.textSecondary, fontSize: 11.5 },
                            ]}
                          >
                            {bucket.metric}
                          </Text>
                        </View>
                      ))}
                    </View>

                    <View
                      style={{
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                        paddingTop: spacing.xs + 2,
                        gap: 2,
                      }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                          Total estimated cost
                        </Text>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            { color: colors.text, fontWeight: '700' },
                          ]}
                        >
                          {usageSummary.totalCostLabel}
                        </Text>
                      </View>
                      <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                        Local speech and unreported provider costs count as $0.00.
                      </Text>
                    </View>
                  </>
                )}
              </ScrollView>
            ) : menuView === 'confirm-end' && canEndCall ? (
              <View style={{ padding: spacing.md, gap: spacing.sm }}>
                <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                  End call for everyone?
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>
                  Closes the room. Transcript and proposals stay saved.
                </Text>
                <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => setMenuView('main')}
                    style={({ pressed }) => ({
                      flex: 1,
                      paddingVertical: 7,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.surface,
                      alignItems: 'center',
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                      Cancel
                    </Text>
                  </Pressable>
                  <Pressable
                    accessibilityRole="button"
                    disabled={busyCallId === call.id}
                    onPress={() => void handleEnd()}
                    style={({ pressed }) => ({
                      flex: 1,
                      paddingVertical: 7,
                      borderRadius: radius.sm,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                      alignItems: 'center',
                      opacity: busyCallId === call.id ? 0.55 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                      End call
                    </Text>
                  </Pressable>
                </View>
              </View>
            ) : (
              <>
                {isActive && isOwner ? <CallActionsRow call={call} /> : null}

                <Pressable
                  accessibilityRole="button"
                  onPress={() => setMenuView('usage')}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.sm + 2,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm + 4,
                    borderBottomWidth: 1,
                    borderBottomColor: colors.borderSubtle,
                    backgroundColor: pressed ? colors.neutralSoft : 'transparent',
                  })}
                >
                  <Icon name="clock" size={16} color={colors.textSecondary} />
                  <View style={{ flex: 1, gap: 1 }}>
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
                      Usage &amp; cost
                    </Text>
                    <Text
                      style={[
                        typography.caption,
                        typography.tabular,
                        { color: colors.textMuted, fontSize: 11.5 },
                      ]}
                    >
                      {usageSummary ? `${usageSummary.totalCostLabel} estimated` : 'No usage yet'}
                    </Text>
                  </View>
                  <Icon name="chevron-right" size={14} color={colors.textMuted} />
                </Pressable>

                <Pressable
                  accessibilityRole="button"
                  onPress={() => {
                    closeMenu();
                    router.push('/hub?section=voice' as never);
                  }}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.sm + 2,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm + 4,
                    borderBottomWidth: canEndCall ? 1 : 0,
                    borderBottomColor: colors.borderSubtle,
                    backgroundColor: pressed ? colors.neutralSoft : 'transparent',
                  })}
                >
                  <Icon name="settings" size={16} color={colors.textSecondary} />
                  <View style={{ flex: 1, gap: 1 }}>
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
                      Voice &amp; privacy settings
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>
                      Transcription &amp; audio policy
                    </Text>
                  </View>
                </Pressable>

                {canEndCall ? (
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => setMenuView('confirm-end')}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.sm + 2,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm + 4,
                      backgroundColor: pressed ? colors.dangerSoft : 'transparent',
                    })}
                  >
                    <Icon name="phone-down" size={16} color={colors.danger} />
                    <View style={{ flex: 1, gap: 1 }}>
                      <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600', fontSize: 13.5 }]}>
                        End call for everyone
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>
                        Closes room, keeps transcript
                      </Text>
                    </View>
                  </Pressable>
                ) : null}
              </>
            )}
          </View>
        </View>
      ) : null}
    </View>
  );
}
