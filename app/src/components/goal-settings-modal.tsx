import * as Haptics from 'expo-haptics';
import React, { useEffect, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';

import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import {
  MAX_GOAL_DAILY_TURN_BUDGET,
  MAX_GOAL_FLAT_CHECKINS,
  MIN_GOAL_DAILY_TURN_BUDGET,
  MIN_GOAL_FLAT_CHECKINS,
  parseGoalDailyTurnBudget,
  parseGoalFlatCheckins,
} from '@/lib/goals';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  GoalAutonomy,
  GoalCheckinCadence,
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

export interface GoalSettingsModalProps {
  topOffset: number;
  dailyTurnBudget: number;
  checkinCadence: GoalCheckinCadence;
  stopAfterFlatCheckins: number;
  canEditBudgetAndCadence: boolean;
  autonomy?: GoalAutonomy;
  canEditAutonomy: boolean;
  /** The project's own switches; a goal never has more autonomy than its project. */
  projectAgentEdits: boolean;
  projectAutoMerge: boolean;
  saving: boolean;
  onSaveGoalSettings: (patch: UpdateGoalInput) => Promise<void> | void;
  onChangeAutonomy: (patch: UpdateGoalAutonomyInput) => void;
  onClose: () => void;
}

function tapFeedback() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function SettingToggleRow({
  label,
  subtitle,
  value,
  disabled,
  onToggle,
}: {
  label: string;
  subtitle: string;
  value: boolean;
  disabled: boolean;
  onToggle: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="switch"
      accessibilityState={{ checked: value, disabled }}
      disabled={disabled}
      onPress={() => {
        tapFeedback();
        onToggle();
      }}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: 9,
        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
        opacity: disabled ? 0.6 : 1,
      })}
    >
      <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
          {label}
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
          {subtitle}
        </Text>
      </View>
      <View
        style={{
          width: 38,
          height: 22,
          borderRadius: 11,
          padding: 2,
          justifyContent: 'center',
          backgroundColor: value ? colors.accent : colors.surfaceMuted,
          borderWidth: 1,
          borderColor: value ? colors.accentBorder : colors.border,
        }}
      >
        <View
          style={{
            width: 16,
            height: 16,
            borderRadius: 8,
            backgroundColor: value ? colors.onAccent : colors.textSecondary,
            alignSelf: value ? 'flex-end' : 'flex-start',
          }}
        />
      </View>
    </Pressable>
  );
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
        paddingVertical: 7,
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

/** Per-goal settings dropdown anchored under the gear icon (budget, cadence, stop rules, and autonomy). */
export function GoalSettingsModal({
  topOffset,
  dailyTurnBudget,
  checkinCadence,
  stopAfterFlatCheckins,
  canEditBudgetAndCadence,
  autonomy,
  canEditAutonomy,
  projectAgentEdits,
  projectAutoMerge,
  saving,
  onSaveGoalSettings,
  onChangeAutonomy,
  onClose,
}: GoalSettingsModalProps) {
  const { colors } = useAppTheme();
  const { height: windowHeight } = useWindowDimensions();
  const [confirmingAutoMerge, setConfirmingAutoMerge] = useState(false);

  const [budgetText, setBudgetText] = useState(String(dailyTurnBudget));
  const [flatText, setFlatText] = useState(String(stopAfterFlatCheckins));
  const [cadence, setCadence] = useState<GoalCheckinCadence>(checkinCadence);

  useEffect(() => {
    setBudgetText(String(dailyTurnBudget));
    setFlatText(String(stopAfterFlatCheckins));
    setCadence(checkinCadence);
  }, [checkinCadence, dailyTurnBudget, stopAfterFlatCheckins]);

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

  const agentEditsNote = !projectAgentEdits
    ? 'Off for the whole project, so agents only reply'
    : autonomy?.agent_edits
      ? 'Agents may edit code when another agent asks'
      : 'Agents only reply unless you ask';
  const autoMergeNote = !autonomy?.auto_merge
    ? 'Each PR waits for your approval'
    : projectAutoMerge
      ? 'PRs merge after cross-model review'
      : 'Project auto-merge is off, so PRs still wait for you';

  const maxPanelHeight = Math.max(260, Math.min(540, windowHeight - topOffset - 24));

  return (
    <Modal visible transparent animationType="fade" onRequestClose={onClose}>
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{ flex: 1 }}
      >
        <Pressable style={{ flex: 1, backgroundColor: 'rgba(6, 10, 18, 0.35)' }} onPress={onClose}>
          <Pressable
            onPress={(e) => e.stopPropagation()}
            style={{
              position: 'absolute',
              top: topOffset,
              right: spacing.md,
              width: 316,
              maxWidth: '92%',
              maxHeight: maxPanelHeight,
              backgroundColor: colors.surface,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              boxShadow: colors.shadowCard,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 6,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderBottomWidth: 1,
                borderBottomColor: colors.borderSubtle,
                backgroundColor: colors.surfaceRaised,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <Icon name="settings" size={14} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700', fontSize: 12.5 }]}>
                  Goal Settings
                </Text>
              </View>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close goal settings"
                onPress={onClose}
                style={({ pressed }) => ({
                  width: 24,
                  height: 24,
                  borderRadius: radius.full,
                  alignItems: 'center',
                  justifyContent: 'center',
                  opacity: pressed ? 0.65 : 1,
                })}
              >
                <Icon name="close" size={13} color={colors.textMuted} />
              </Pressable>
            </View>

            <ScrollView keyboardShouldPersistTaps="handled">
              {canEditBudgetAndCadence ? (
                <View
                  style={{
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm + 2,
                    gap: spacing.sm + 2,
                  }}
                >
                  <View style={{ gap: 6 }}>
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'baseline',
                        justifyContent: 'space-between',
                        gap: spacing.xs,
                      }}
                    >
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
                        Daily turn budget
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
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
                          height: 34,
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
                              paddingVertical: 4,
                              borderRadius: radius.full,
                              borderWidth: 1,
                              borderColor: active ? colors.accentBorder : colors.border,
                              backgroundColor: active
                                ? colors.accentSoft
                                : pressed
                                  ? colors.surfaceRaised
                                  : colors.canvas,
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
                                  fontSize: 11.5,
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
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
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
                              paddingHorizontal: spacing.sm + 2,
                              paddingVertical: 5,
                              borderRadius: radius.full,
                              borderWidth: 1,
                              borderColor: active ? colors.accentBorder : colors.border,
                              backgroundColor: active
                                ? colors.accentSoft
                                : pressed
                                  ? colors.surfaceRaised
                                  : colors.canvas,
                              opacity: saving ? 0.55 : 1,
                            })}
                          >
                            <Text
                              style={[
                                typography.caption,
                                {
                                  color: active ? colors.accent : colors.textSecondary,
                                  fontWeight: active ? '700' : '600',
                                  fontSize: 11.5,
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
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
                        Pause after flat check-ins
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                        1–50
                      </Text>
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
                          height: 34,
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
                    <Text style={[typography.caption, { color: colors.danger, fontSize: 11.5 }]}>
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
                        minHeight: 34,
                        borderRadius: radius.sm,
                        backgroundColor: colors.accent,
                        alignItems: 'center',
                        justifyContent: 'center',
                        opacity: !fieldsValid || saving ? 0.5 : pressed ? 0.85 : 1,
                      })}
                    >
                      <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                        {saving ? 'Saving…' : 'Save settings'}
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              ) : null}

              {canEditAutonomy && autonomy ? (
                <View
                  style={{
                    borderTopWidth: canEditBudgetAndCadence ? 1 : 0,
                    borderTopColor: colors.borderSubtle,
                    paddingVertical: 4,
                  }}
                >
                  <SettingToggleRow
                    label="Autonomous edits"
                    subtitle={agentEditsNote}
                    value={autonomy.agent_edits}
                    disabled={saving}
                    onToggle={() => onChangeAutonomy({ agent_edits: !autonomy.agent_edits })}
                  />
                  <SettingToggleRow
                    label="Auto-merge PRs"
                    subtitle={autoMergeNote}
                    value={autonomy.auto_merge}
                    disabled={saving}
                    onToggle={() => {
                      if (autonomy.auto_merge) {
                        onChangeAutonomy({ auto_merge: false });
                      } else {
                        setConfirmingAutoMerge(true);
                      }
                    }}
                  />

                  {confirmingAutoMerge && !autonomy.auto_merge ? (
                    <View
                      style={{
                        gap: spacing.xs,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.text }]}>
                        {"Let this goal's PRs merge without your approval?"}
                      </Text>
                      <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                        <ConfirmButton label="Cancel" onPress={() => setConfirmingAutoMerge(false)} />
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
              ) : null}
            </ScrollView>
          </Pressable>
        </Pressable>
      </KeyboardAvoidingView>
    </Modal>
  );
}
