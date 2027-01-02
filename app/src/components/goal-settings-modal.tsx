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
import { Badge } from '@/components/badge';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { CreatorTabSwitcher, type CreatorTab } from '@/components/settings/agent-prompt-creator';
import { sortSelectableAgents } from '@/lib/agent-prompt-creators';
import {
  buildAutonomyPresetPatch,
  goalCrewRoleLabel,
  MAX_GOAL_DAILY_TURN_BUDGET,
  MAX_GOAL_FLAT_CHECKINS,
  MAX_GOAL_MAX_CONCURRENT_TASKS,
  MIN_GOAL_DAILY_TURN_BUDGET,
  MIN_GOAL_FLAT_CHECKINS,
  MIN_GOAL_MAX_CONCURRENT_TASKS,
  nextGoalCrewRole,
  normalizeGoalAutonomy,
  parseGoalDailyTurnBudget,
  parseGoalFlatCheckins,
} from '@/lib/goals';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  GoalAutonomy,
  GoalAutonomyLevel,
  GoalCheckinCadence,
  GoalCrewMember,
  UpdateGoalAutonomyInput,
  UpdateGoalInput,
} from '@/types/bridge';

const BUDGET_PRESETS = [10, 25, 50, 100] as const;

const CADENCE_OPTIONS: { key: GoalCheckinCadence; label: string }[] = [
  { key: 'manual', label: 'Manual' },
  { key: 'every_6h', label: 'Every 6h' },
  { key: 'daily', label: 'Daily' },
  { key: 'on_merge', label: 'On merge' },
];

const AUTONOMY_TABS: readonly CreatorTab<GoalAutonomyLevel>[] = [
  { key: 'advise', label: 'Advise' },
  { key: 'plan_and_build', label: 'Plan & Build' },
  { key: 'full_auto', label: 'Full Auto' },
];

export interface GoalSettingsModalProps {
  visible: boolean;
  dailyTurnBudget: number;
  checkinCadence: GoalCheckinCadence;
  stopAfterFlatCheckins: number;
  canEditBudgetAndCadence: boolean;
  autonomy?: GoalAutonomy;
  canEditAutonomy: boolean;
  /** The project's own switches; a goal never has more autonomy than its project. */
  projectAgentEdits: boolean;
  projectAutoMerge: boolean;
  enabledMeetingsCount?: number;
  totalMeetingsCount?: number;
  saving: boolean;
  onSaveGoalSettings: (patch: UpdateGoalInput) => Promise<void> | void;
  onChangeAutonomy: (patch: UpdateGoalAutonomyInput) => void;
  onManageMeetings?: () => void;
  onAddMeeting?: () => void;
  onClose: () => void;
}

function tapFeedback() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function ConfirmButton({
  label,
  primary,
  onPress,
}: {
  label: string;
  primary?: boolean;
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      onPress={() => {
        tapFeedback();
        onPress();
      }}
      style={({ pressed }) => ({
        flex: 1,
        alignItems: 'center',
        paddingVertical: 8,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: primary ? colors.accentBorder : colors.border,
        backgroundColor: primary ? colors.accentSoft : colors.surface,
        opacity: pressed ? 0.78 : 1,
      })}
    >
      <Text
        style={[
          typography.caption,
          { color: primary ? colors.accent : colors.textSecondary, fontWeight: '700' },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );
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
        tapFeedback();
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

/** Spacious per-goal settings sheet: Autonomy Level, Goal Crew, Budget & Cadence, and Meetings shortcut. */
export function GoalSettingsModal({
  visible,
  dailyTurnBudget,
  checkinCadence,
  stopAfterFlatCheckins,
  canEditBudgetAndCadence,
  autonomy,
  canEditAutonomy,
  projectAgentEdits,
  projectAutoMerge,
  enabledMeetingsCount = 0,
  totalMeetingsCount = 0,
  saving,
  onSaveGoalSettings,
  onChangeAutonomy,
  onManageMeetings,
  onAddMeeting,
  onClose,
}: GoalSettingsModalProps) {
  const { colors } = useAppTheme();
  const { agents, humanMembersById } = useBridgeStore();
  const [confirmingFullAuto, setConfirmingFullAuto] = useState(false);
  const [confirmingAutoMerge, setConfirmingAutoMerge] = useState(false);

  const [budgetText, setBudgetText] = useState(String(dailyTurnBudget));
  const [flatText, setFlatText] = useState(String(stopAfterFlatCheckins));
  const [cadence, setCadence] = useState<GoalCheckinCadence>(checkinCadence);

  const normalizedAutonomy = useMemo(() => normalizeGoalAutonomy(autonomy), [autonomy]);
  const sortedAgents = useMemo(
    () => sortSelectableAgents(agents, { humanIds: humanMembersById.keys() }),
    [agents, humanMembersById],
  );

  useEffect(() => {
    if (!visible) return;
    setBudgetText(String(dailyTurnBudget));
    setFlatText(String(stopAfterFlatCheckins));
    setCadence(checkinCadence);
    setConfirmingFullAuto(false);
    setConfirmingAutoMerge(false);
  }, [checkinCadence, dailyTurnBudget, stopAfterFlatCheckins, visible]);

  const parsedBudget = parseGoalDailyTurnBudget(budgetText);
  const parsedFlat = parseGoalFlatCheckins(flatText);
  const fieldsValid = parsedBudget !== null && parsedFlat !== null;
  const hasGoalChanges =
    parsedBudget !== dailyTurnBudget ||
    parsedFlat !== stopAfterFlatCheckins ||
    cadence !== checkinCadence;

  const stepBudget = (delta: number) => {
    const base = parsedBudget ?? dailyTurnBudget;
    const next = Math.max(
      MIN_GOAL_DAILY_TURN_BUDGET,
      Math.min(MAX_GOAL_DAILY_TURN_BUDGET, base + delta),
    );
    setBudgetText(String(next));
  };

  const stepFlat = (delta: number) => {
    const base = parsedFlat ?? stopAfterFlatCheckins;
    const next = Math.max(
      MIN_GOAL_FLAT_CHECKINS,
      Math.min(MAX_GOAL_FLAT_CHECKINS, base + delta),
    );
    setFlatText(String(next));
  };

  const handleSave = () => {
    if (!fieldsValid || !hasGoalChanges || saving) return;
    const patch: UpdateGoalInput = {};
    if (parsedBudget !== dailyTurnBudget) patch.daily_turn_budget = parsedBudget;
    if (parsedFlat !== stopAfterFlatCheckins) patch.stop_after_flat_checkins = parsedFlat;
    if (cadence !== checkinCadence) patch.checkin_cadence = cadence;
    void onSaveGoalSettings(patch);
  };

  const handleSelectAutonomyLevel = (level: GoalAutonomyLevel) => {
    if (saving || level === normalizedAutonomy.autonomy_level) return;
    if (level === 'full_auto') {
      setConfirmingAutoMerge(false);
      setConfirmingFullAuto(true);
      return;
    }
    setConfirmingFullAuto(false);
    setConfirmingAutoMerge(false);
    onChangeAutonomy(buildAutonomyPresetPatch(level));
  };

  const handleToggleCrewMember = (agentId: string) => {
    if (saving) return;
    tapFeedback();
    const current = normalizedAutonomy.crew;
    const exists = current.some((m) => m.agent_id.toLowerCase() === agentId.toLowerCase());
    const nextCrew: GoalCrewMember[] = exists
      ? current.filter((m) => m.agent_id.toLowerCase() !== agentId.toLowerCase())
      : [...current, { agent_id: agentId, role: current.length === 0 ? 'lead' : 'builder' }];
    onChangeAutonomy({ crew: nextCrew });
  };

  const handleCycleCrewRole = (agentId: string) => {
    if (saving) return;
    tapFeedback();
    const nextCrew = normalizedAutonomy.crew.map((m) =>
      m.agent_id.toLowerCase() === agentId.toLowerCase()
        ? { ...m, role: nextGoalCrewRole(m.role) }
        : m,
    );
    onChangeAutonomy({ crew: nextCrew });
  };

  const autonomyLevelDescription =
    normalizedAutonomy.autonomy_level === 'advise'
      ? 'Read-only check-ins and planning suggestions; agents do not modify code or drive tasks.'
      : normalizedAutonomy.autonomy_level === 'full_auto'
        ? projectAutoMerge
          ? 'Agents plan, build, auto-drive tasks, and auto-merge PRs once CI and cross-model review pass.'
          : 'Full Auto is selected, though project auto-merge is currently off so PRs still wait for your approval.'
        : projectAgentEdits
          ? 'Agents plan milestones/tasks, hold meetings, and build PRs automatically; every PR waits for your approval.'
          : 'Project worktree edits are currently off, so agents stay read-only until project edits are allowed.';

  const sectionCardStyle = {
    backgroundColor: colors.surfaceMuted,
    borderRadius: radius.md,
    borderCurve: 'continuous' as const,
    borderWidth: 1,
    borderColor: colors.borderSubtle,
    padding: spacing.md,
    gap: spacing.sm + 2,
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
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
            title="Goal Settings"
            left={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close goal settings"
                onPress={onClose}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingRight: spacing.sm,
                  opacity: pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.subhead, { color: colors.textSecondary }]}>Done</Text>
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
            {/* 1. Autonomy Level & Execution Controls */}
            {canEditAutonomy && autonomy ? (
              <View style={sectionCardStyle}>
                <View style={{ gap: 2 }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    AUTONOMY LEVEL
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                    {autonomyLevelDescription}
                  </Text>
                </View>

                <CreatorTabSwitcher
                  tabs={AUTONOMY_TABS}
                  activeKey={normalizedAutonomy.autonomy_level}
                  onSelect={handleSelectAutonomyLevel}
                  disabled={saving}
                />

                {confirmingFullAuto ? (
                  <View
                    style={{
                      padding: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.warningSoft,
                      borderWidth: 1,
                      borderColor: colors.warningBorder,
                      gap: spacing.sm,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                      Enable Full Auto? Agents will plan, auto-drive tasks, and auto-merge PRs once CI and cross-model review pass.
                    </Text>
                    <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                      <ConfirmButton
                        label="Cancel"
                        onPress={() => setConfirmingFullAuto(false)}
                      />
                      <ConfirmButton
                        label="Enable Full Auto"
                        primary
                        onPress={() => {
                          setConfirmingFullAuto(false);
                          onChangeAutonomy(buildAutonomyPresetPatch('full_auto'));
                        }}
                      />
                    </View>
                  </View>
                ) : null}

                {/* Toggles */}
                <View
                  style={{
                    borderRadius: radius.sm,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                    overflow: 'hidden',
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm + 2,
                    }}
                  >
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        Auto-drive queue
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        Automatically hand out ready goal tasks and nudge stalled work.
                      </Text>
                    </View>
                    <BridgeSwitch
                      accessibilityLabel="Auto-drive queue"
                      value={normalizedAutonomy.auto_drive}
                      disabled={saving || normalizedAutonomy.autonomy_level === 'advise'}
                      onValueChange={(next) => onChangeAutonomy({ auto_drive: next })}
                    />
                  </View>

                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm + 2,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                    }}
                  >
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        Max parallel tasks
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        Concurrent active tasks auto-driven for this goal (1–8).
                      </Text>
                    </View>
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                      <StepButton
                        label="−"
                        accessibilityLabel="Decrease max parallel tasks"
                        disabled={
                          saving ||
                          normalizedAutonomy.max_concurrent_tasks <= MIN_GOAL_MAX_CONCURRENT_TASKS
                        }
                        onPress={() =>
                          onChangeAutonomy({
                            max_concurrent_tasks: Math.max(
                              MIN_GOAL_MAX_CONCURRENT_TASKS,
                              normalizedAutonomy.max_concurrent_tasks - 1,
                            ),
                          })
                        }
                      />
                      <Text
                        style={[
                          typography.subhead,
                          typography.tabular,
                          { color: colors.text, fontWeight: '700', minWidth: 22, textAlign: 'center' },
                        ]}
                      >
                        {normalizedAutonomy.max_concurrent_tasks}
                      </Text>
                      <StepButton
                        label="+"
                        accessibilityLabel="Increase max parallel tasks"
                        disabled={
                          saving ||
                          normalizedAutonomy.max_concurrent_tasks >= MAX_GOAL_MAX_CONCURRENT_TASKS
                        }
                        onPress={() =>
                          onChangeAutonomy({
                            max_concurrent_tasks: Math.min(
                              MAX_GOAL_MAX_CONCURRENT_TASKS,
                              normalizedAutonomy.max_concurrent_tasks + 1,
                            ),
                          })
                        }
                      />
                    </View>
                  </View>

                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm + 2,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                    }}
                  >
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        Auto-resume daily
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        Resume automatically at UTC 00:00 after hitting the daily turn budget.
                      </Text>
                    </View>
                    <BridgeSwitch
                      accessibilityLabel="Auto-resume daily"
                      value={normalizedAutonomy.auto_resume_daily}
                      disabled={saving}
                      onValueChange={(next) => onChangeAutonomy({ auto_resume_daily: next })}
                    />
                  </View>

                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm + 2,
                      borderTopWidth: 1,
                      borderTopColor: colors.borderSubtle,
                    }}
                  >
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        Auto-merge PRs
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        {!normalizedAutonomy.auto_merge
                          ? 'Each PR waits for your approval card'
                          : projectAutoMerge
                            ? 'PRs merge after CI & cross-model review pass'
                            : 'Project auto-merge is off, so PRs still wait for you'}
                      </Text>
                    </View>
                    <BridgeSwitch
                      accessibilityLabel="Auto-merge PRs"
                      tone="warning"
                      value={normalizedAutonomy.auto_merge}
                      disabled={saving}
                      onValueChange={(next) => {
                        if (!next) {
                          setConfirmingAutoMerge(false);
                          onChangeAutonomy({
                            auto_merge: false,
                            autonomy_level:
                              normalizedAutonomy.autonomy_level === 'full_auto'
                                ? 'plan_and_build'
                                : normalizedAutonomy.autonomy_level,
                          });
                        } else {
                          setConfirmingAutoMerge(true);
                        }
                      }}
                    />
                  </View>

                  {confirmingAutoMerge && !normalizedAutonomy.auto_merge ? (
                    <View
                      style={{
                        gap: spacing.xs,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                        backgroundColor: colors.warningSoft,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                        {"Let this goal's PRs merge without your approval?"}
                      </Text>
                      <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                        <ConfirmButton
                          label="Cancel"
                          onPress={() => setConfirmingAutoMerge(false)}
                        />
                        <ConfirmButton
                          label="Allow"
                          primary
                          onPress={() => {
                            setConfirmingAutoMerge(false);
                            onChangeAutonomy({ auto_merge: true });
                          }}
                        />
                      </View>
                    </View>
                  ) : null}
                </View>
              </View>
            ) : null}

            {/* 2. Goal Crew */}
            {canEditAutonomy && autonomy ? (
              <View style={sectionCardStyle}>
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    GOAL CREW
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {normalizedAutonomy.crew.length === 0
                      ? 'Auto-picks project agents'
                      : `${normalizedAutonomy.crew.length} assigned · tap role to cycle`}
                  </Text>
                </View>

                {sortedAgents.length === 0 ? (
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    No project agents registered yet.
                  </Text>
                ) : (
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                    {sortedAgents.map((agent) => {
                      const member = normalizedAutonomy.crew.find(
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
                            backgroundColor: active ? colors.accentSoft : colors.surface,
                            overflow: 'hidden',
                          }}
                        >
                          <Pressable
                            accessibilityRole="checkbox"
                            accessibilityLabel={`Assign ${agent.display_name || agent.agent_id} to goal crew`}
                            accessibilityState={{ checked: active, disabled: saving }}
                            aria-checked={active}
                            disabled={saving}
                            onPress={() => handleToggleCrewMember(agent.agent_id)}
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
                              accessibilityLabel={`Role for ${agent.display_name || agent.agent_id}: ${goalCrewRoleLabel(member.role)}`}
                              disabled={saving}
                              onPress={() => handleCycleCrewRole(agent.agent_id)}
                              style={{
                                minHeight: 36,
                                justifyContent: 'center',
                                paddingHorizontal: spacing.sm,
                                borderLeftWidth: 1,
                                borderLeftColor: colors.accentBorder,
                              }}
                            >
                              <Text
                                style={[
                                  typography.caption,
                                  { color: colors.accent, fontWeight: '700', fontSize: 11 },
                                ]}
                              >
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
            ) : null}

            {/* 3. Budget & Cadence */}
            {canEditBudgetAndCadence ? (
              <View style={sectionCardStyle}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                  BUDGET &amp; CADENCE
                </Text>

                <View style={{ gap: 6 }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'baseline',
                      justifyContent: 'space-between',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                      Daily turn budget
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      turns / day (UTC)
                    </Text>
                  </View>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                    <StepButton
                      label="−"
                      accessibilityLabel="Decrease daily turn budget"
                      disabled={saving || (parsedBudget !== null && parsedBudget <= MIN_GOAL_DAILY_TURN_BUDGET)}
                      onPress={() => stepBudget(-5)}
                    />
                    <BridgeTextInput
                      accessibilityLabel="Daily turn budget"
                      value={budgetText}
                      onChangeText={setBudgetText}
                      keyboardType="number-pad"
                      editable={!saving}
                      style={{
                        flex: 1,
                        height: 36,
                        borderWidth: 1,
                        borderColor: parsedBudget === null ? colors.dangerBorder : colors.border,
                        borderRadius: radius.sm,
                        backgroundColor: colors.canvas,
                        color: colors.text,
                        paddingHorizontal: spacing.sm,
                        fontSize: 14,
                        fontWeight: '600',
                        textAlign: 'center',
                      }}
                    />
                    <StepButton
                      label="+"
                      accessibilityLabel="Increase daily turn budget"
                      disabled={saving || (parsedBudget !== null && parsedBudget >= MAX_GOAL_DAILY_TURN_BUDGET)}
                      onPress={() => stepBudget(5)}
                    />
                  </View>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    {BUDGET_PRESETS.map((preset) => {
                      const active = parsedBudget === preset;
                      return (
                        <Pressable
                          key={preset}
                          accessibilityRole="button"
                          accessibilityLabel={`Set budget to ${preset} turns per day`}
                          disabled={saving}
                          onPress={() => {
                            tapFeedback();
                            setBudgetText(String(preset));
                          }}
                          style={({ pressed }) => ({
                            paddingHorizontal: spacing.sm + 2,
                            paddingVertical: 5,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active
                              ? colors.accentSoft
                              : pressed
                                ? colors.surfaceRaised
                                : colors.surface,
                            opacity: saving ? 0.55 : 1,
                          })}
                        >
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              {
                                color: active ? colors.accent : colors.textSecondary,
                                fontWeight: active ? '700' : '600',
                              },
                            ]}
                          >
                            {`${preset}`}
                          </Text>
                        </Pressable>
                      );
                    })}
                  </View>
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                    Check-in cadence
                  </Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    {CADENCE_OPTIONS.map((opt) => {
                      const active = cadence === opt.key;
                      return (
                        <Pressable
                          key={opt.key}
                          accessibilityRole="button"
                          accessibilityState={{ selected: active }}
                          disabled={saving}
                          onPress={() => {
                            tapFeedback();
                            setCadence(opt.key);
                          }}
                          style={({ pressed }) => ({
                            paddingHorizontal: spacing.sm + 4,
                            paddingVertical: 6,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active
                              ? colors.accentSoft
                              : pressed
                                ? colors.surfaceRaised
                                : colors.surface,
                            opacity: saving ? 0.55 : 1,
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
                </View>

                <View style={{ gap: 6 }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'baseline',
                      justifyContent: 'space-between',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                      Pause after flat check-ins
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>1–50</Text>
                  </View>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                    <StepButton
                      label="−"
                      accessibilityLabel="Decrease flat check-in limit"
                      disabled={saving || (parsedFlat !== null && parsedFlat <= MIN_GOAL_FLAT_CHECKINS)}
                      onPress={() => stepFlat(-1)}
                    />
                    <BridgeTextInput
                      accessibilityLabel="Pause after flat check-ins"
                      value={flatText}
                      onChangeText={setFlatText}
                      keyboardType="number-pad"
                      editable={!saving}
                      style={{
                        flex: 1,
                        height: 36,
                        borderWidth: 1,
                        borderColor: parsedFlat === null ? colors.dangerBorder : colors.border,
                        borderRadius: radius.sm,
                        backgroundColor: colors.canvas,
                        color: colors.text,
                        paddingHorizontal: spacing.sm,
                        fontSize: 14,
                        fontWeight: '600',
                        textAlign: 'center',
                      }}
                    />
                    <StepButton
                      label="+"
                      accessibilityLabel="Increase flat check-in limit"
                      disabled={saving || (parsedFlat !== null && parsedFlat >= MAX_GOAL_FLAT_CHECKINS)}
                      onPress={() => stepFlat(1)}
                    />
                  </View>
                </View>

                {!fieldsValid ? (
                  <Text style={[typography.caption, { color: colors.danger }]}>
                    Budget must be 1–500 turns/day; flat check-ins must be 1–50.
                  </Text>
                ) : null}

                {hasGoalChanges ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Save goal settings"
                    disabled={!fieldsValid || saving}
                    onPress={handleSave}
                    style={({ pressed }) => ({
                      minHeight: 40,
                      borderRadius: radius.md,
                      backgroundColor: colors.accent,
                      alignItems: 'center',
                      justifyContent: 'center',
                      opacity: !fieldsValid || saving ? 0.5 : pressed ? 0.85 : 1,
                    })}
                  >
                    <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                      {saving ? 'Saving…' : 'Save settings'}
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            ) : null}

            {/* 4. Repeatable Meetings Shortcut */}
            {onManageMeetings || onAddMeeting ? (
              <View style={sectionCardStyle}>
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    REPEATABLE MEETINGS
                  </Text>
                  <Badge
                    label={
                      totalMeetingsCount > 0
                        ? `${enabledMeetingsCount} enabled · ${totalMeetingsCount} total`
                        : 'None scheduled'
                    }
                    tone={enabledMeetingsCount > 0 ? 'accent' : 'muted'}
                  />
                </View>
                <Text style={[typography.caption, { color: colors.textSecondary }]}>
                  Schedule sequential multi-agent discussions with a designated Scribe to plan and commit tasks.
                </Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                  {onManageMeetings ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => {
                        tapFeedback();
                        onClose();
                        onManageMeetings();
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 6,
                        minHeight: 36,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.surface,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Icon name="message" size={14} color={colors.text} />
                      <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                        Open Meetings Tab
                      </Text>
                    </Pressable>
                  ) : null}
                  {onAddMeeting ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => {
                        tapFeedback();
                        onClose();
                        onAddMeeting();
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 6,
                        minHeight: 36,
                        paddingHorizontal: spacing.md,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        backgroundColor: colors.accentSoft,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Icon name="plus" size={14} color={colors.accent} />
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                        Add Meeting
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              </View>
            ) : null}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
