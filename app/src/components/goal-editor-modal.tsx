import React, { useEffect, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { ModalHeader } from '@/components/modal-header';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  CreateGoalInput,
  Goal,
  GoalCheckinCadence,
  GoalDirection,
  GoalKind,
} from '@/types/bridge';

const CADENCE_OPTIONS: { key: GoalCheckinCadence; label: string }[] = [
  { key: 'manual', label: 'Manual' },
  { key: 'every_6h', label: 'Every 6h' },
  { key: 'daily', label: 'Daily' },
  { key: 'on_merge', label: 'On merge' },
];

export function GoalEditorModal({
  visible,
  projectSlug,
  onClose,
  onCreated,
}: {
  visible: boolean;
  projectSlug: string;
  onClose: () => void;
  onCreated: (goal: Goal) => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, showToast } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';

  const [title, setTitle] = useState('');
  const [statement, setStatement] = useState('');
  const [kind, setKind] = useState<GoalKind>('numeric');
  const [direction, setDirection] = useState<GoalDirection>('lower');
  const [metricName, setMetricName] = useState('');
  const [metricUnit, setMetricUnit] = useState('');
  const [verifySuite, setVerifySuite] = useState('');
  const [baselineText, setBaselineText] = useState('');
  const [targetText, setTargetText] = useState('');
  const [checklistText, setChecklistText] = useState('');
  const [cadence, setCadence] = useState<GoalCheckinCadence>('manual');
  const [budgetText, setBudgetText] = useState('10');
  const [stopFlatText, setStopFlatText] = useState('3');
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!visible) return;
    setTitle('');
    setStatement('');
    setKind('numeric');
    setDirection('lower');
    setMetricName('');
    setMetricUnit('');
    setVerifySuite('');
    setBaselineText('');
    setTargetText('');
    setChecklistText('');
    setCadence('manual');
    setBudgetText('10');
    setStopFlatText('3');
    setSubmitting(false);
  }, [visible]);

  const parsedBudget = Number(budgetText.trim());
  const parsedStopFlat = Number(stopFlatText.trim());
  const budgetValid = Number.isInteger(parsedBudget) && parsedBudget >= 1 && parsedBudget <= 500;
  const stopFlatValid =
    Number.isInteger(parsedStopFlat) && parsedStopFlat >= 1 && parsedStopFlat <= 50;

  const parseOptionalNumber = (raw: string): number | undefined | 'invalid' => {
    const trimmed = raw.trim();
    if (!trimmed) return undefined;
    const n = Number(trimmed);
    return Number.isFinite(n) ? n : 'invalid';
  };

  const baselineVal = kind === 'numeric' ? parseOptionalNumber(baselineText) : undefined;
  const targetVal = kind === 'numeric' ? parseOptionalNumber(targetText) : undefined;
  const boundsValid =
    baselineVal !== 'invalid' &&
    targetVal !== 'invalid' &&
    (baselineVal === undefined ||
      targetVal === undefined ||
      (direction === 'lower' ? targetVal < baselineVal : targetVal > baselineVal));

  const canSubmit =
    title.trim().length > 0 &&
    projectSlug.trim().length > 0 &&
    budgetValid &&
    stopFlatValid &&
    boundsValid &&
    !submitting;

  const handleSubmit = async () => {
    if (!canSubmit) return;
    setSubmitting(true);
    try {
      const checklistLines =
        kind === 'checklist'
          ? checklistText
              .split('\n')
              .map((line) => line.trim())
              .filter(Boolean)
              .slice(0, 50)
              .map((text, idx) => ({ id: `step-${idx + 1}`, text, done: false }))
          : [];

      const payload: CreateGoalInput = {
        title: title.trim(),
        statement: statement.trim(),
        kind,
        status: 'draft',
        metric_name: kind === 'numeric' ? metricName.trim() || undefined : undefined,
        metric_unit: kind === 'numeric' ? metricUnit.trim() || undefined : undefined,
        direction: kind === 'numeric' ? direction : undefined,
        verify_suite: kind === 'numeric' ? verifySuite.trim() || undefined : undefined,
        baseline_value: kind === 'numeric' && typeof baselineVal === 'number' ? baselineVal : undefined,
        target_value: kind === 'numeric' && typeof targetVal === 'number' ? targetVal : undefined,
        checklist: checklistLines,
        daily_turn_budget: parsedBudget,
        checkin_cadence: cadence,
        stop_after_flat_checkins: parsedStopFlat,
      };
      const created = await api.createGoal(projectSlug, payload);
      showToast(`Created draft goal "${created.title}"`, 'success');
      onCreated(created);
      onClose();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to create goal', 'danger');
    } finally {
      setSubmitting(false);
    }
  };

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

  const renderPillRow = <T extends string>(
    options: { key: T; label: string }[],
    selected: T,
    onSelect: (val: T) => void,
  ) => (
    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
      {options.map((opt) => {
        const active = selected === opt.key;
        return (
          <Pressable
            key={opt.key}
            accessibilityRole="button"
            accessibilityState={{ selected: active }}
            onPress={() => onSelect(opt.key)}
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
  );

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
            maxWidth: Platform.OS === 'ios' ? undefined : 540,
            maxHeight: Platform.OS === 'ios' ? undefined : '92%',
            backgroundColor: colors.surface,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title="New Goal"
            left={
              <Pressable
                accessibilityRole="button"
                onPress={onClose}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingRight: spacing.sm,
                  opacity: pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.subhead, { color: colors.textSecondary }]}>Cancel</Text>
              </Pressable>
            }
            right={
              <Pressable
                accessibilityRole="button"
                disabled={!canSubmit}
                onPress={handleSubmit}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                  opacity: !canSubmit ? 0.4 : pressed ? 0.7 : 1,
                })}
              >
                {submitting ? (
                  <BridgeLoader size={18} />
                ) : (
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '700' }]}>
                    Create
                  </Text>
                )}
              </Pressable>
            }
          />

          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md, paddingBottom: spacing.xxl }}
          >
            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Title</Text>
              <BridgeTextInput
                value={title}
                onChangeText={setTitle}
                placeholder="e.g. Make Bridge MCP 100× faster"
                placeholderTextColor={colors.textMuted}
                style={inputStyle}
              />
            </View>

            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Statement &amp; constraints</Text>
              <BridgeTextInput
                value={statement}
                onChangeText={setStatement}
                placeholder="What outcome should agents work toward, and what stays fixed?"
                placeholderTextColor={colors.textMuted}
                multiline
                numberOfLines={3}
                style={[inputStyle, { minHeight: 74, textAlignVertical: 'top' }]}
              />
            </View>

            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Progress mode</Text>
              {renderPillRow(
                [
                  { key: 'numeric', label: 'Numeric benchmark' },
                  { key: 'checklist', label: 'Qualitative checklist' },
                ],
                kind,
                setKind,
              )}
            </View>

            {kind === 'numeric' ? (
              <>
                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>Direction</Text>
                  {renderPillRow(
                    [
                      { key: 'lower', label: 'Lower is better' },
                      { key: 'higher', label: 'Higher is better' },
                    ],
                    direction,
                    setDirection,
                  )}
                </View>

                <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
                  <View style={{ flex: 1, minWidth: 140, gap: 6 }}>
                    <Text style={labelStyle}>Metric name</Text>
                    <BridgeTextInput
                      value={metricName}
                      onChangeText={setMetricName}
                      placeholder="p95 latency"
                      placeholderTextColor={colors.textMuted}
                      style={inputStyle}
                    />
                  </View>
                  <View style={{ flex: 1, minWidth: 100, gap: 6 }}>
                    <Text style={labelStyle}>Unit</Text>
                    <BridgeTextInput
                      value={metricUnit}
                      onChangeText={setMetricUnit}
                      placeholder="ms"
                      placeholderTextColor={colors.textMuted}
                      style={inputStyle}
                    />
                  </View>
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>Verify suite name (optional)</Text>
                  <BridgeTextInput
                    value={verifySuite}
                    onChangeText={setVerifySuite}
                    placeholder="Admin-configured suite, e.g. mcp_bench"
                    placeholderTextColor={colors.textMuted}
                    autoCapitalize="none"
                    style={inputStyle}
                  />
                </View>

                <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
                  <View style={{ flex: 1, minWidth: 120, gap: 6 }}>
                    <Text style={labelStyle}>Baseline (optional)</Text>
                    <BridgeTextInput
                      value={baselineText}
                      onChangeText={setBaselineText}
                      placeholder="Seeded by 1st run"
                      placeholderTextColor={colors.textMuted}
                      keyboardType="decimal-pad"
                      style={inputStyle}
                    />
                  </View>
                  <View style={{ flex: 1, minWidth: 120, gap: 6 }}>
                    <Text style={labelStyle}>Target</Text>
                    <BridgeTextInput
                      value={targetText}
                      onChangeText={setTargetText}
                      placeholder="4.2"
                      placeholderTextColor={colors.textMuted}
                      keyboardType="decimal-pad"
                      style={inputStyle}
                    />
                  </View>
                </View>
                {!boundsValid ? (
                  <Text style={[typography.caption, { color: colors.danger }]}>
                    {direction === 'lower'
                      ? 'Enter finite numbers with target less than baseline.'
                      : 'Enter finite numbers with target greater than baseline.'}
                  </Text>
                ) : null}
              </>
            ) : (
              <View style={{ gap: 6 }}>
                <Text style={labelStyle}>Checklist steps (one per line)</Text>
                <BridgeTextInput
                  value={checklistText}
                  onChangeText={setChecklistText}
                  placeholder={'Deny-by-default manifest live\nRemote runner verified over Tailscale'}
                  placeholderTextColor={colors.textMuted}
                  multiline
                  numberOfLines={4}
                  style={[inputStyle, { minHeight: 96, textAlignVertical: 'top' }]}
                />
              </View>
            )}

            <View style={{ gap: 6 }}>
              <Text style={labelStyle}>Check-in cadence</Text>
              {renderPillRow(CADENCE_OPTIONS, cadence, setCadence)}
            </View>

            <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
              <View style={{ flex: 1, minWidth: 120, gap: 6 }}>
                <Text style={labelStyle}>Daily turn budget</Text>
                <BridgeTextInput
                  value={budgetText}
                  onChangeText={setBudgetText}
                  keyboardType="number-pad"
                  style={inputStyle}
                />
              </View>
              <View style={{ flex: 1, minWidth: 120, gap: 6 }}>
                <Text style={labelStyle}>Pause after flat check-ins</Text>
                <BridgeTextInput
                  value={stopFlatText}
                  onChangeText={setStopFlatText}
                  keyboardType="number-pad"
                  style={inputStyle}
                />
              </View>
            </View>
            {!budgetValid || !stopFlatValid ? (
              <Text style={[typography.caption, { color: colors.danger }]}>
                Budget must be 1–500 turns/day; flat check-ins must be 1–50.
              </Text>
            ) : null}

            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                gap: 4,
              }}
            >
              <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                Trust &amp; merge policy
              </Text>
              <Text style={[typography.caption, { color: colors.textSecondary }]}>
                {`New goals start as Draft${isAdmin ? ' (activate from the detail page once ready)' : ' (an admin activates it)'}. Only hub-measured passing verification runs move numeric progress. Each goal PR needs your approval card unless you turn on auto-merge in the goal\u2019s settings.`}
              </Text>
            </View>
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
