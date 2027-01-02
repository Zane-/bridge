import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { sortSelectableAgents } from '@/lib/agent-prompt-creators';
import {
  goalCrewRoleLabel,
  MAX_MEETING_INTERVAL_MINS,
  MAX_MEETING_MAX_TURNS,
  MAX_MEETING_ROUNDS,
  MIN_MEETING_INTERVAL_MINS,
  MIN_MEETING_MAX_TURNS,
  MIN_MEETING_ROUNDS,
  nextGoalCrewRole,
} from '@/lib/goals';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  GoalCrewMember,
  GoalMeetingConfig,
  GoalMeetingPostMode,
  GoalMeetingScheduleKind,
  UpsertGoalMeetingConfigInput,
} from '@/types/bridge';

interface MeetingPreset {
  key: string;
  label: string;
  title: string;
  agenda: string;
  schedule_kind: GoalMeetingScheduleKind;
  interval_mins?: number;
  discussion_rounds: number;
  max_turns: number;
}

const MEETING_PRESETS: readonly MeetingPreset[] = [
  {
    key: 'strategy',
    label: 'Strategy & Planning Sync',
    title: 'Crew Strategy Sync',
    agenda:
      'Review goal progress, debate high-leverage ideas, unblock stuck work, and commit the next wave of milestones, tasks, and experiments.',
    schedule_kind: 'interval',
    interval_mins: 360,
    discussion_rounds: 2,
    max_turns: 8,
  },
  {
    key: 'standup',
    label: 'Blocker Standup',
    title: 'Blocker & Queue Standup',
    agenda:
      'Identify stalled tasks, failing checks, or missing prerequisites. Agree on crisp unblocking steps and re-prioritize the queue.',
    schedule_kind: 'on_queue_empty',
    discussion_rounds: 1,
    max_turns: 6,
  },
  {
    key: 'critique',
    label: 'Architecture Critique',
    title: 'Architecture & Benchmark Critique',
    agenda:
      'Challenge current assumptions, evaluate recent experiment results, surface risks and regressions, and propose focused follow-up experiments.',
    schedule_kind: 'on_merge',
    discussion_rounds: 2,
    max_turns: 8,
  },
  {
    key: 'custom',
    label: 'Custom',
    title: '',
    agenda: '',
    schedule_kind: 'manual',
    discussion_rounds: 2,
    max_turns: 8,
  },
];

interface ScheduleChoice {
  key: string;
  label: string;
  schedule_kind: GoalMeetingScheduleKind;
  interval_mins?: number;
}

const SCHEDULE_CHOICES: readonly ScheduleChoice[] = [
  { key: '2h', label: 'Every 2h', schedule_kind: 'interval', interval_mins: 120 },
  { key: '6h', label: 'Every 6h', schedule_kind: 'interval', interval_mins: 360 },
  { key: 'daily', label: 'Daily', schedule_kind: 'interval', interval_mins: 1440 },
  { key: 'queue', label: 'When queue empties', schedule_kind: 'on_queue_empty' },
  { key: 'merge', label: 'On PR merge', schedule_kind: 'on_merge' },
  { key: 'manual', label: 'Manual only', schedule_kind: 'manual' },
];

function tapHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function StepButton({
  label,
  accessibilityLabel,
  disabled,
  onPress,
}: {
  label: string;
  accessibilityLabel: string;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel}
      disabled={disabled}
      onPress={() => {
        tapHaptic();
        onPress();
      }}
      style={({ pressed }) => ({
        width: 34,
        height: 34,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: colors.border,
        backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
        alignItems: 'center',
        justifyContent: 'center',
        opacity: disabled ? 0.45 : 1,
      })}
    >
      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700', lineHeight: 18 }]}>
        {label}
      </Text>
    </Pressable>
  );
}

export interface GoalMeetingEditorModalProps {
  visible: boolean;
  config: GoalMeetingConfig | null;
  defaultCrew?: GoalCrewMember[];
  saving: boolean;
  onSave: (payload: UpsertGoalMeetingConfigInput, existingId?: string) => Promise<void> | void;
  onDelete?: (configId: string) => Promise<void> | void;
  onClose: () => void;
}

/** Sheet modal for creating or editing a repeatable multi-agent Goal Meeting config. */
export function GoalMeetingEditorModal({
  visible,
  config,
  defaultCrew = [],
  saving,
  onSave,
  onDelete,
  onClose,
}: GoalMeetingEditorModalProps) {
  const { colors } = useAppTheme();
  const { agents, humanMembersById } = useBridgeStore();

  const sortedAgents = useMemo(
    () => sortSelectableAgents(agents, { humanIds: humanMembersById.keys() }),
    [agents, humanMembersById],
  );

  const [title, setTitle] = useState('');
  const [agendaPrompt, setAgendaPrompt] = useState('');
  const [enabled, setEnabled] = useState(true);
  const [scheduleKind, setScheduleKind] = useState<GoalMeetingScheduleKind>('interval');
  const [intervalMinsText, setIntervalMinsText] = useState('360');
  const [participants, setParticipants] = useState<GoalCrewMember[]>([]);
  const [scribeAgentId, setScribeAgentId] = useState<string | null>(null);
  const [discussionRounds, setDiscussionRounds] = useState(2);
  const [maxTurns, setMaxTurns] = useState(8);
  const [allowActions, setAllowActions] = useState(true);
  const [postMode, setPostMode] = useState<GoalMeetingPostMode>('linked_thread_with_recap');
  const [confirmDelete, setConfirmDelete] = useState(false);

  useEffect(() => {
    if (!visible) return;
    setConfirmDelete(false);
    if (config) {
      setTitle(config.title);
      setAgendaPrompt(config.agenda_prompt);
      setEnabled(config.enabled);
      setScheduleKind(config.schedule_kind);
      setIntervalMinsText(String(config.interval_mins ?? 360));
      setParticipants(config.participants ?? []);
      setScribeAgentId(config.scribe_agent_id ?? null);
      setDiscussionRounds(config.discussion_rounds || 2);
      setMaxTurns(config.max_turns || 8);
      setAllowActions(config.allow_actions);
      setPostMode(config.post_mode || 'linked_thread_with_recap');
    } else {
      const preset = MEETING_PRESETS[0];
      setTitle(preset.title);
      setAgendaPrompt(preset.agenda);
      setEnabled(true);
      setScheduleKind(preset.schedule_kind);
      setIntervalMinsText(String(preset.interval_mins ?? 360));
      setParticipants(defaultCrew);
      setScribeAgentId(null);
      setDiscussionRounds(preset.discussion_rounds);
      setMaxTurns(preset.max_turns);
      setAllowActions(true);
      setPostMode('linked_thread_with_recap');
    }
  }, [config, defaultCrew, visible]);

  const parsedInterval = Number(intervalMinsText.trim());
  const intervalValid =
    scheduleKind !== 'interval' ||
    (Number.isInteger(parsedInterval) &&
      parsedInterval >= MIN_MEETING_INTERVAL_MINS &&
      parsedInterval <= MAX_MEETING_INTERVAL_MINS);
  const canSave = title.trim().length > 0 && intervalValid && !saving;

  const toggleParticipant = (agentId: string) => {
    tapHaptic();
    setParticipants((prev) => {
      const exists = prev.some((m) => m.agent_id.toLowerCase() === agentId.toLowerCase());
      if (exists) {
        const next = prev.filter((m) => m.agent_id.toLowerCase() !== agentId.toLowerCase());
        if (scribeAgentId && scribeAgentId.toLowerCase() === agentId.toLowerCase()) {
          setScribeAgentId(null);
        }
        return next;
      }
      return [...prev, { agent_id: agentId, role: prev.length === 0 ? 'lead' : 'builder' }];
    });
  };

  const cycleParticipantRole = (agentId: string) => {
    tapHaptic();
    setParticipants((prev) =>
      prev.map((m) =>
        m.agent_id.toLowerCase() === agentId.toLowerCase()
          ? { ...m, role: nextGoalCrewRole(m.role) }
          : m,
      ),
    );
  };

  const applyPreset = (preset: MeetingPreset) => {
    tapHaptic();
    if (preset.title) setTitle(preset.title);
    if (preset.agenda) setAgendaPrompt(preset.agenda);
    setScheduleKind(preset.schedule_kind);
    if (preset.interval_mins) setIntervalMinsText(String(preset.interval_mins));
    setDiscussionRounds(preset.discussion_rounds);
    setMaxTurns(preset.max_turns);
  };

  const handleSubmit = () => {
    if (!canSave) return;
    const payload: UpsertGoalMeetingConfigInput = {
      title: title.trim(),
      enabled,
      schedule_kind: scheduleKind,
      interval_mins: scheduleKind === 'interval' ? parsedInterval : null,
      participants,
      scribe_agent_id: scribeAgentId,
      agenda_prompt: agendaPrompt.trim(),
      discussion_rounds: discussionRounds,
      max_turns: maxTurns,
      allow_actions: allowActions,
      post_mode: postMode,
    };
    void onSave(payload, config?.id);
  };

  const scribeCandidates = useMemo(() => {
    if (participants.length > 0) {
      return participants.map((p) => {
        const match = sortedAgents.find(
          (a) => a.agent_id.toLowerCase() === p.agent_id.toLowerCase(),
        );
        return {
          agent_id: p.agent_id,
          label: match?.display_name || `@${p.agent_id}`,
        };
      });
    }
    return sortedAgents.map((a) => ({
      agent_id: a.agent_id,
      label: a.display_name || `@${a.agent_id}`,
    }));
  }, [participants, sortedAgents]);

  const labelStyle = [typography.caption, { color: colors.textSecondary, fontWeight: '600' as const }];
  const inputStyle = {
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radius.md,
    backgroundColor: colors.canvas,
    color: colors.text,
    paddingHorizontal: spacing.md,
    paddingVertical: 10,
    fontSize: 14,
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={() => {
        if (!saving) onClose();
      }}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{
          flex: 1,
          backgroundColor: Platform.OS === 'ios' ? colors.surface : colors.overlay,
          justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'center',
          alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
          padding: Platform.OS === 'ios' ? 0 : spacing.md,
        }}
      >
        <View
          style={{
            flex: Platform.OS === 'ios' ? 1 : undefined,
            width: '100%',
            maxWidth: Platform.OS === 'ios' ? undefined : 560,
            maxHeight: Platform.OS === 'ios' ? undefined : '92%',
            backgroundColor: colors.surface,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title={config ? 'Edit Meeting' : 'New Goal Meeting'}
            left={
              <Pressable
                accessibilityRole="button"
                disabled={saving}
                onPress={onClose}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingRight: spacing.sm,
                  opacity: saving ? 0.5 : pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.subhead, { color: colors.textSecondary }]}>Cancel</Text>
              </Pressable>
            }
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={config ? 'Save meeting' : 'Create meeting'}
                disabled={!canSave}
                onPress={handleSubmit}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                  opacity: !canSave ? 0.4 : pressed ? 0.7 : 1,
                })}
              >
                {saving ? (
                  <BridgeLoader size={18} />
                ) : (
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '700' }]}>
                    {config ? 'Save' : 'Create'}
                  </Text>
                )}
              </Pressable>
            }
          />

          <ScrollView
            keyboardShouldPersistTaps="handled"
            automaticallyAdjustKeyboardInsets
            contentContainerStyle={{
              padding: spacing.lg,
              gap: spacing.md,
              paddingBottom: spacing.xxl,
            }}
          >
            {!config ? (
              <View style={{ gap: 6 }}>
                <Text style={labelStyle}>Agenda presets</Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {MEETING_PRESETS.map((preset) => (
                    <Pressable
                      key={preset.key}
                      accessibilityRole="button"
                      disabled={saving}
                      onPress={() => applyPreset(preset)}
                      style={({ pressed }) => ({
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                        {preset.label}
                      </Text>
                    </Pressable>
                  ))}
                </View>
              </View>
            ) : null}

            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Meeting title</Text>
              <BridgeTextInput
                accessibilityLabel="Meeting title"
                value={title}
                onChangeText={setTitle}
                placeholder="e.g. Crew Strategy Sync"
                placeholderTextColor={colors.textMuted}
                editable={!saving}
                style={inputStyle}
              />
            </View>

            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Agenda prompt</Text>
              <BridgeTextInput
                accessibilityLabel="Meeting agenda"
                value={agendaPrompt}
                onChangeText={setAgendaPrompt}
                placeholder="What should agents discuss, challenge, and decide?"
                placeholderTextColor={colors.textMuted}
                multiline
                numberOfLines={3}
                editable={!saving}
                style={[inputStyle, { minHeight: 84, textAlignVertical: 'top' }]}
              />
            </View>

            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Schedule trigger</Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {SCHEDULE_CHOICES.map((opt) => {
                  const active =
                    scheduleKind === opt.schedule_kind &&
                    (opt.schedule_kind !== 'interval' || parsedInterval === opt.interval_mins);
                  return (
                    <Pressable
                      key={opt.key}
                      accessibilityRole="button"
                      accessibilityState={{ selected: active }}
                      disabled={saving}
                      onPress={() => {
                        tapHaptic();
                        setScheduleKind(opt.schedule_kind);
                        if (opt.interval_mins) setIntervalMinsText(String(opt.interval_mins));
                      }}
                      style={({ pressed }) => ({
                        minHeight: 34,
                        paddingHorizontal: spacing.md,
                        justifyContent: 'center',
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
              {scheduleKind === 'interval' ? (
                <View style={{ gap: 4, marginTop: 4 }}>
                  <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      Interval (minutes)
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      60–10080
                    </Text>
                  </View>
                  <BridgeTextInput
                    accessibilityLabel="Meeting interval minutes"
                    value={intervalMinsText}
                    onChangeText={setIntervalMinsText}
                    keyboardType="number-pad"
                    editable={!saving}
                    style={[
                      inputStyle,
                      { borderColor: intervalValid ? colors.border : colors.dangerBorder },
                    ]}
                  />
                  {!intervalValid ? (
                    <Text style={[typography.caption, { color: colors.danger }]}>
                      Interval must be an integer between 60 and 10,080 minutes.
                    </Text>
                  ) : null}
                </View>
              ) : null}
            </View>

            {/* Participants & Roles */}
            <View style={{ gap: 6 }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <Text style={labelStyle}>Participants</Text>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {participants.length === 0
                    ? 'Defaults to Goal Crew'
                    : `${participants.length} selected · tap role to cycle`}
                </Text>
              </View>

              {sortedAgents.length === 0 ? (
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  No agents registered yet. Participants will default to available project agents.
                </Text>
              ) : (
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                  {sortedAgents.map((agent) => {
                    const member = participants.find(
                      (m) => m.agent_id.toLowerCase() === agent.agent_id.toLowerCase(),
                    );
                    const active = Boolean(member);
                    return (
                      <View
                        key={agent.agent_id}
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          borderRadius: radius.full,
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : colors.border,
                          backgroundColor: active ? colors.accentSoft : colors.canvas,
                          overflow: 'hidden',
                        }}
                      >
                        <Pressable
                          accessibilityRole="checkbox"
                          accessibilityLabel={`Include ${agent.display_name || agent.agent_id} in meeting`}
                          accessibilityState={{ checked: active, disabled: saving }}
                          aria-checked={active}
                          disabled={saving}
                          onPress={() => toggleParticipant(agent.agent_id)}
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 6,
                            minHeight: 36,
                            paddingLeft: 6,
                            paddingRight: active ? 6 : spacing.sm + 2,
                          }}
                        >
                          <Avatar
                            name={agent.display_name || agent.agent_id}
                            agentId={agent.agent_id}
                            avatarUrl={agent.avatar_url}
                            size={20}
                            online={agent.online}
                          />
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.caption,
                              {
                                color: active ? colors.accent : colors.text,
                                fontWeight: active ? '700' : '600',
                              },
                            ]}
                          >
                            {agent.display_name || `@${agent.agent_id}`}
                          </Text>
                        </Pressable>
                        {member ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={`Cycle role for ${agent.display_name || agent.agent_id}`}
                            disabled={saving}
                            onPress={() => cycleParticipantRole(agent.agent_id)}
                            style={{
                              minHeight: 36,
                              justifyContent: 'center',
                              paddingHorizontal: spacing.sm,
                              borderLeftWidth: 1,
                              borderLeftColor: colors.accentBorder,
                            }}
                          >
                            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11 }]}>
                              {goalCrewRoleLabel(member.role)}
                            </Text>
                          </Pressable>
                        ) : null}
                      </View>
                    );
                  })}
                </View>
              )}
            </View>

            {/* Designated Scribe */}
            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Designated Scribe (commits agreed tasks)</Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                <Pressable
                  accessibilityRole="button"
                  accessibilityState={{ selected: scribeAgentId === null }}
                  disabled={saving}
                  onPress={() => {
                    tapHaptic();
                    setScribeAgentId(null);
                  }}
                  style={{
                    minHeight: 32,
                    paddingHorizontal: spacing.sm + 2,
                    justifyContent: 'center',
                    borderRadius: radius.full,
                    borderWidth: 1,
                    borderColor: scribeAgentId === null ? colors.accentBorder : colors.border,
                    backgroundColor: scribeAgentId === null ? colors.accentSoft : colors.surfaceMuted,
                  }}
                >
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: scribeAgentId === null ? colors.accent : colors.textSecondary,
                        fontWeight: scribeAgentId === null ? '700' : '600',
                      },
                    ]}
                  >
                    Auto (Lead)
                  </Text>
                </Pressable>
                {scribeCandidates.map((cand) => {
                  const active = scribeAgentId?.toLowerCase() === cand.agent_id.toLowerCase();
                  return (
                    <Pressable
                      key={cand.agent_id}
                      accessibilityRole="button"
                      accessibilityState={{ selected: active }}
                      disabled={saving}
                      onPress={() => {
                        tapHaptic();
                        setScribeAgentId(cand.agent_id);
                      }}
                      style={{
                        minHeight: 32,
                        paddingHorizontal: spacing.sm + 2,
                        justifyContent: 'center',
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {cand.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            {/* Rounds & Max Turns */}
            <View style={{ flexDirection: 'row', gap: spacing.md, flexWrap: 'wrap' }}>
              <View style={{ flex: 1, minWidth: 140, gap: 6 }}>
                <Text style={labelStyle}>Discussion rounds (1–3)</Text>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                  <StepButton
                    label="−"
                    accessibilityLabel="Decrease discussion rounds"
                    disabled={saving || discussionRounds <= MIN_MEETING_ROUNDS}
                    onPress={() => setDiscussionRounds((r) => Math.max(MIN_MEETING_ROUNDS, r - 1))}
                  />
                  <Text
                    style={[
                      typography.headline,
                      typography.tabular,
                      { color: colors.text, minWidth: 28, textAlign: 'center' },
                    ]}
                  >
                    {discussionRounds}
                  </Text>
                  <StepButton
                    label="+"
                    accessibilityLabel="Increase discussion rounds"
                    disabled={saving || discussionRounds >= MAX_MEETING_ROUNDS}
                    onPress={() => setDiscussionRounds((r) => Math.min(MAX_MEETING_ROUNDS, r + 1))}
                  />
                </View>
              </View>

              <View style={{ flex: 1, minWidth: 140, gap: 6 }}>
                <Text style={labelStyle}>Max turns (2–20)</Text>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                  <StepButton
                    label="−"
                    accessibilityLabel="Decrease max meeting turns"
                    disabled={saving || maxTurns <= MIN_MEETING_MAX_TURNS}
                    onPress={() => setMaxTurns((t) => Math.max(MIN_MEETING_MAX_TURNS, t - 1))}
                  />
                  <Text
                    style={[
                      typography.headline,
                      typography.tabular,
                      { color: colors.text, minWidth: 28, textAlign: 'center' },
                    ]}
                  >
                    {maxTurns}
                  </Text>
                  <StepButton
                    label="+"
                    accessibilityLabel="Increase max meeting turns"
                    disabled={saving || maxTurns >= MAX_MEETING_MAX_TURNS}
                    onPress={() => setMaxTurns((t) => Math.min(MAX_MEETING_MAX_TURNS, t + 1))}
                  />
                </View>
              </View>
            </View>

            {/* Transcript Mode */}
            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Transcript mode</Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {(
                  [
                    { key: 'linked_thread_with_recap', label: 'Linked thread + recap' },
                    { key: 'goal_thread_inline', label: 'Inline in goal thread' },
                  ] as const
                ).map((opt) => {
                  const active = postMode === opt.key;
                  return (
                    <Pressable
                      key={opt.key}
                      accessibilityRole="button"
                      accessibilityState={{ selected: active }}
                      disabled={saving}
                      onPress={() => {
                        tapHaptic();
                        setPostMode(opt.key);
                      }}
                      style={{
                        minHeight: 34,
                        paddingHorizontal: spacing.md,
                        justifyContent: 'center',
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                          },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            {/* Switches */}
            <View
              style={{
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                backgroundColor: colors.surfaceMuted,
                overflow: 'hidden',
              }}
            >
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                  padding: spacing.md,
                }}
              >
                <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    Allow Scribe actions
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Discussion rounds stay read-only; Scribe commits agreed milestones, tasks, and experiments.
                  </Text>
                </View>
                <BridgeSwitch
                  accessibilityLabel="Allow Scribe actions"
                  value={allowActions}
                  disabled={saving}
                  onValueChange={setAllowActions}
                />
              </View>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                  padding: spacing.md,
                  borderTopWidth: 1,
                  borderTopColor: colors.borderSubtle,
                }}
              >
                <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    Schedule enabled
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Run automatically on the configured trigger when this goal is active.
                  </Text>
                </View>
                <BridgeSwitch
                  accessibilityLabel="Schedule enabled"
                  value={enabled}
                  disabled={saving}
                  onValueChange={setEnabled}
                />
              </View>
            </View>

            {config && onDelete ? (
              <View
                style={{
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  backgroundColor: colors.dangerSoft,
                  gap: spacing.sm,
                }}
              >
                {confirmDelete ? (
                  <>
                    <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                      Remove this repeatable meeting schedule? Past meeting transcripts remain intact.
                    </Text>
                    <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                      <Pressable
                        accessibilityRole="button"
                        disabled={saving}
                        onPress={() => void onDelete(config.id)}
                        style={{
                          minHeight: 34,
                          paddingHorizontal: spacing.md,
                          borderRadius: radius.sm,
                          backgroundColor: colors.danger,
                          justifyContent: 'center',
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                          Confirm Delete
                        </Text>
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setConfirmDelete(false)}
                        style={{
                          minHeight: 34,
                          paddingHorizontal: spacing.md,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          justifyContent: 'center',
                        }}
                      >
                        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                          Cancel
                        </Text>
                      </Pressable>
                    </View>
                  </>
                ) : (
                  <Pressable
                    accessibilityRole="button"
                    disabled={saving}
                    onPress={() => setConfirmDelete(true)}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 6,
                      minHeight: 34,
                    }}
                  >
                    <Icon name="trash" size={14} color={colors.danger} />
                    <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                      Delete Meeting Schedule
                    </Text>
                  </Pressable>
                )}
              </View>
            ) : null}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
