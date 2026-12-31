import React, { useMemo, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import {
  getCallAgentReplyBudget,
  getCallAgentStateDisplay,
  getCallHealthSummary,
  isAudioSpeakerActive,
  isCallParticipantPresent,
  type VoiceIdentity,
} from '@/lib/voice';
import { FLOOR_STATE_DISPLAY, getAgentFloorState } from '@/lib/voice-hands';
import { useBridgeStore } from '@/state/bridge-store';
import { useVoiceStore } from '@/state/voice-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Call, CallLine } from '@/types/bridge';

export function CallParticipantsTab({
  call,
  activeSpeaker,
  activeAudioSpeakers = [],
}: {
  call: Call;
  activeSpeaker: CallLine | null;
  activeAudioSpeakers?: VoiceIdentity[];
}) {
  const { colors } = useAppTheme();
  const { agents, caller, showToast } = useBridgeStore();
  const {
    mediaAvailable,
    audioCallId,
    audioConnected,
    audioConnecting,
    audioMuted,
    audioMicStarting,
    audioError,
    inviteAgent,
    removeAgent,
    callOnAgent,
    micMode,
    micMuted,
    pttHeld,
  } = useVoiceStore();

  const audioOnThisCall = audioCallId === call.id && audioConnected;
  const audioConnectingThisCall = audioCallId === call.id && audioConnecting;
  const effectiveMicMuted = audioOnThisCall && micMode === 'open' ? audioMuted : micMuted;
  const micStartingThisCall = audioOnThisCall && audioMicStarting;

  const [inviteOpen, setInviteOpen] = useState(false);
  const [busyHandle, setBusyHandle] = useState<string | null>(null);

  const handleAsk = async (agentId: string) => {
    setBusyHandle(agentId);
    try {
      await callOnAgent(call.id, agentId);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not ask the agent', 'danger');
    } finally {
      setBusyHandle(null);
    }
  };

  const isCallActive = call.ended_at === null;
  const inCall = isCallParticipantPresent(call, caller?.agent_id ?? '', 'human');
  const isOwner = caller?.role === 'admin';
  const health = getCallHealthSummary(call);

  const humans = useMemo(
    () => call.participants.filter((p) => p.kind === 'human'),
    [call.participants],
  );
  const callAgents = useMemo(
    () => call.participants.filter((p) => p.kind === 'agent'),
    [call.participants],
  );
  const invitableAgents = useMemo(() => {
    const present = new Set(
      callAgents.filter((p) => p.left_at === null).map((p) => p.handle.toLowerCase()),
    );
    return agents.filter((a) => !present.has(a.agent_id.toLowerCase()));
  }, [agents, callAgents]);

  const handleInvite = async (agentId: string) => {
    setBusyHandle(agentId);
    try {
      await inviteAgent(call.id, agentId);
      setInviteOpen(false);
      showToast(`Invited ${agentId} (read-only call session)`, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not invite agent', 'danger');
    } finally {
      setBusyHandle(null);
    }
  };

  const handleRemove = async (agentId: string) => {
    setBusyHandle(agentId);
    try {
      await removeAgent(call.id, agentId);
      showToast(`Removed ${agentId} from call`, 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not remove agent', 'danger');
    } finally {
      setBusyHandle(null);
    }
  };

  return (
    <View style={{ gap: spacing.md }}>
      {/* Humans card */}
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.lg,
          backgroundColor: colors.surfaceRaised,
          borderWidth: 1,
          borderColor: colors.border,
          gap: spacing.sm,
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
          <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
            {`Humans (${humans.length})`}
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Verified from Bridge sign-in
          </Text>
        </View>

        {humans.length === 0 ? (
          <Text style={[typography.subhead, { color: colors.textMuted }]}>
            No people have joined this call yet.
          </Text>
        ) : (
          <View style={{ gap: spacing.sm }}>
            {humans.map((p) => {
              const present = p.left_at === null;
              const isMe = caller?.agent_id?.toLowerCase() === p.handle.toLowerCase();
              const isSpeaking =
                present &&
                ((activeSpeaker?.kind === 'human' &&
                  activeSpeaker.speaker.toLowerCase() === p.handle.toLowerCase()) ||
                  (audioOnThisCall &&
                    isAudioSpeakerActive(activeAudioSpeakers, 'human', p.handle)));
              const isHost = call.started_by.toLowerCase() === p.handle.toLowerCase();

              const micBadge = !present
                ? { label: 'Left', tone: 'muted' as const }
                : !mediaAvailable && isMe
                  ? { label: 'Hub joined · audio pending', tone: 'warning' as const }
                  : isMe && audioConnectingThisCall
                    ? { label: 'Connecting audio', tone: 'neutral' as const }
                    : isMe && !audioOnThisCall
                      ? { label: 'Joined · no audio', tone: 'warning' as const }
                      : isMe && micStartingThisCall && micMode === 'open'
                        ? { label: 'Starting mic', tone: 'neutral' as const }
                        : isMe && audioError && effectiveMicMuted && micMode === 'open'
                          ? { label: 'Listening · mic off', tone: 'warning' as const }
                          : isMe
                            ? micMode === 'ptt'
                              ? pttHeld
                                ? { label: 'PTT · Talking', tone: 'success' as const }
                                : { label: 'PTT · Ready', tone: 'neutral' as const }
                              : effectiveMicMuted
                                ? { label: 'Mic muted', tone: 'danger' as const }
                                : { label: 'Mic on · Open', tone: 'success' as const }
                            : isSpeaking
                              ? { label: 'Speaking', tone: 'accent' as const }
                              : { label: 'In call', tone: 'success' as const };

              return (
                <View
                  key={`human-${p.handle}`}
                  style={{
                    padding: spacing.sm + 2,
                    borderRadius: radius.md,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: isSpeaking ? colors.accentBorder : colors.border,
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.sm,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.sm + 2,
                      flex: 1,
                      minWidth: 180,
                    }}
                  >
                    <Avatar name={p.handle} agentId={p.handle} size={36} isAdmin={isHost} />
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: 6,
                        }}
                      >
                        <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                          {p.handle}
                        </Text>
                        {isHost ? <Badge label="Host" tone="accent" /> : null}
                        <Badge label={micBadge.label} tone={micBadge.tone} />
                      </View>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        {isMe
                          ? audioOnThisCall
                            ? 'Echo cancellation & noise suppression on by default'
                            : mediaAvailable
                              ? 'Reconnect audio in this browser tab to talk and listen'
                              : 'Echo cancellation & noise suppression default on when audio is available'
                          : present
                            ? 'Connected via Bridge sign-in'
                            : 'Left call'}
                      </Text>
                    </View>
                  </View>
                </View>
              );
            })}
          </View>
        )}
      </View>

      {/* Agents card */}
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.lg,
          backgroundColor: colors.surfaceRaised,
          borderWidth: 1,
          borderColor: colors.border,
          gap: spacing.sm,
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
          <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
            {`Agents (${callAgents.length})`}
          </Text>
          {isOwner && isCallActive ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => setInviteOpen((open) => !open)}
              style={({ pressed }) => ({
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 5,
                borderRadius: radius.sm,
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: inviteOpen ? colors.accentBorder : colors.border,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Text
                style={[
                  typography.caption,
                  { color: inviteOpen ? colors.accent : colors.text, fontWeight: '600' },
                ]}
              >
                {inviteOpen ? 'Close' : '+ Invite agent'}
              </Text>
            </Pressable>
          ) : null}
        </View>

        {inviteOpen && isOwner && isCallActive ? (
          <View
            style={{
              padding: spacing.sm + 2,
              borderRadius: radius.md,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              gap: spacing.xs,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Issues a single-project read-only bcall_ credential when the agent runner connects.
            </Text>
            {invitableAgents.length === 0 ? (
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                All registered agents are already in this call.
              </Text>
            ) : (
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                {invitableAgents.map((agent) => (
                  <Pressable
                    key={agent.agent_id}
                    accessibilityRole="button"
                    disabled={busyHandle === agent.agent_id}
                    onPress={() => void handleInvite(agent.agent_id)}
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 6,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: busyHandle === agent.agent_id ? 0.55 : pressed ? 0.78 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      {`+ ${agent.display_name || agent.agent_id}`}
                    </Text>
                  </Pressable>
                ))}
              </View>
            )}
          </View>
        ) : null}

        {callAgents.length === 0 ? (
          <Text style={[typography.subhead, { color: colors.textMuted }]}>
            No agents invited to this call yet.
          </Text>
        ) : (
          <View style={{ gap: spacing.sm }}>
            {callAgents.map((agent) => {
              const present = agent.left_at === null;
              const isSpeaking =
                present &&
                ((activeSpeaker?.kind === 'agent' &&
                  activeSpeaker.speaker.toLowerCase() === agent.handle.toLowerCase()) ||
                  (audioOnThisCall &&
                    isAudioSpeakerActive(activeAudioSpeakers, 'agent', agent.handle)));
              const stateDisplay = getCallAgentStateDisplay(agent);
              const replyBudget = getCallAgentReplyBudget(agent);
              const showStateDetail = Boolean(stateDisplay?.detail);
              const detailColor =
                stateDisplay?.tone === 'danger'
                  ? colors.danger
                  : stateDisplay?.tone === 'warning'
                    ? colors.warning
                    : colors.textSecondary;
              const floorState = getAgentFloorState(call, agent.handle, isSpeaking);
              const primaryBadge = !present
                ? { label: isCallActive ? 'Removed' : 'Left', tone: 'muted' as const }
                : stateDisplay?.isHeld
                  ? { label: stateDisplay.label, tone: stateDisplay.tone }
                  : isCallActive
                    ? FLOOR_STATE_DISPLAY[floorState]
                    : { label: 'In call', tone: 'neutral' as const };
              const canAsk =
                isCallActive &&
                present &&
                inCall &&
                !stateDisplay?.isHeld &&
                (floorState === 'listening' || floorState === 'hand_up');
              const showSecondaryStateBadge = !present && Boolean(stateDisplay?.isHeld);
              const budgetBarColor = replyBudget?.exhausted
                ? colors.danger
                : replyBudget && replyBudget.ratio >= 0.8
                  ? colors.warning
                  : colors.accent;

              return (
                <View
                  key={`agent-${agent.handle}`}
                  style={{
                    padding: spacing.sm + 2,
                    borderRadius: radius.md,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: isSpeaking
                      ? colors.accentBorder
                      : present && stateDisplay?.tone === 'danger'
                        ? colors.dangerBorder
                        : present && stateDisplay?.tone === 'warning'
                          ? colors.warningBorder
                          : colors.border,
                    gap: spacing.sm,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.sm,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: spacing.sm + 2,
                        flex: 1,
                        minWidth: 180,
                      }}
                    >
                      <Avatar name={agent.handle} agentId={agent.handle} size={36} />
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: 6,
                          }}
                        >
                          <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                            {agent.handle}
                          </Text>
                          <Badge label={primaryBadge.label} tone={primaryBadge.tone} />
                          {showSecondaryStateBadge && stateDisplay ? (
                            <Badge label={stateDisplay.label} tone={stateDisplay.tone} />
                          ) : null}
                          <Badge label="read-only" tone="muted" />
                        </View>
                        {showStateDetail && stateDisplay?.detail ? (
                          <Text style={[typography.caption, { color: detailColor, lineHeight: 17 }]}>
                            {stateDisplay.detail}
                          </Text>
                        ) : !replyBudget ? (
                          <Text style={[typography.caption, { color: colors.textMuted }]}>
                            Read-only call session
                          </Text>
                        ) : null}
                      </View>
                    </View>

                    {canAsk ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`${floorState === 'hand_up' ? 'Call on' : 'Ask'} ${agent.handle}`}
                        disabled={busyHandle === agent.handle}
                        onPress={() => void handleAsk(agent.handle)}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 5,
                          borderRadius: radius.sm,
                          backgroundColor: colors.accentSoft,
                          borderWidth: 1,
                          borderColor: colors.accentBorder,
                          opacity: busyHandle === agent.handle ? 0.55 : pressed ? 0.78 : 1,
                        })}
                      >
                        <Text
                          style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}
                        >
                          {floorState === 'hand_up' ? 'Call on' : 'Ask'}
                        </Text>
                      </Pressable>
                    ) : null}

                    {isOwner && isCallActive && present ? (
                      <Pressable
                        accessibilityRole="button"
                        disabled={busyHandle === agent.handle}
                        onPress={() => void handleRemove(agent.handle)}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 5,
                          borderRadius: radius.sm,
                          backgroundColor: colors.dangerSoft,
                          borderWidth: 1,
                          borderColor: colors.dangerBorder,
                          opacity: busyHandle === agent.handle ? 0.55 : pressed ? 0.78 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                          Remove
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>

                  {replyBudget ? (
                    <View
                      style={{
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                        paddingTop: spacing.xs + 2,
                        gap: 5,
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
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          Stay reply budget
                        </Text>
                        <Text
                          style={[
                            typography.caption,
                            typography.tabular,
                            {
                              color: replyBudget.exhausted
                                ? colors.danger
                                : replyBudget.ratio >= 0.8
                                  ? colors.warning
                                  : colors.textSecondary,
                              fontWeight: '600',
                            },
                          ]}
                        >
                          {replyBudget.label}
                        </Text>
                      </View>
                      <View
                        accessibilityRole="progressbar"
                        accessibilityLabel={`${agent.handle} reply budget: ${replyBudget.label}`}
                        accessibilityValue={{
                          min: 0,
                          max: replyBudget.budget,
                          now: replyBudget.used,
                        }}
                        style={{
                          height: 4,
                          borderRadius: radius.full,
                          backgroundColor: colors.neutralSoft,
                          overflow: 'hidden',
                        }}
                      >
                        <View
                          style={{
                            width: `${Math.round(replyBudget.ratio * 100)}%`,
                            height: '100%',
                            borderRadius: radius.full,
                            backgroundColor: budgetBarColor,
                          }}
                        />
                      </View>
                    </View>
                  ) : null}
                </View>
              );
            })}
          </View>
        )}
      </View>

      {/* Call Safety & Data Boundary card */}
      <View
        style={{
          padding: spacing.md,
          borderRadius: radius.lg,
          backgroundColor: colors.surfaceRaised,
          borderWidth: 1,
          borderColor: colors.border,
          gap: spacing.sm,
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
          <Text style={[typography.sectionTitle, { color: colors.textMuted, fontSize: 11.5 }]}>
            Call Safety &amp; Data Boundary
          </Text>
          <Badge label="No audio stored" tone="success" />
        </View>

        <View style={{ gap: 4 }}>
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
            {'• Call sessions are strictly read-only ('}
            <Text style={[typography.mono, { fontSize: 11, color: colors.text }]}>bcall_</Text>
            {`, project `}
            <Text style={[typography.mono, { fontSize: 11, color: colors.text }]}>
              {call.project_slug}
            </Text>
            {` only; no bridge_post, bridge_ack, or bridge_typing).`}
          </Text>
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
            {'• Unmasked microphone audio goes to the configured LiveKit server and speech-to-text service for transcription. Only masked text goes to the transcript, call router, and text-to-speech service.'}
          </Text>
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
            {call.ended_at !== null
              ? '• Call has ended. Saved transcript and undecided proposals remain viewable.'
              : health
                ? `• Service health: worker ${call.health?.worker}, STT ${call.health?.stt}, TTS ${call.health?.tts}.`
                : '• Service health: waiting for worker status report.'}
          </Text>
        </View>
      </View>
    </View>
  );
}
