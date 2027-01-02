import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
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
import { BridgeTextInput, type BridgeTextInputRef } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { CreatorTabSwitcher, type CreatorTab } from '@/components/settings/agent-prompt-creator';
import {
  applyPromptPreset,
  buildGoalCraftPrompt,
  deriveGoalThreadTitle,
  formatSelectedAgentsSummary,
  GOAL_PROMPT_PRESETS,
  GOAL_THREAD_CATEGORY,
  GOAL_THREAD_TAGS,
  sortSelectableAgents,
  validateGoalCraftSubmission,
  type AgentPromptPreset,
  type GoalCraftPreference,
} from '@/lib/agent-prompt-creators';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  CreateGoalInput,
  ForumThread,
  Goal,
  GoalCheckinCadence,
  GoalDirection,
  GoalKind,
} from '@/types/bridge';

export type GoalEditorMode = 'manual' | 'agents';

const GOAL_EDITOR_TABS: readonly CreatorTab<GoalEditorMode>[] = [
  { key: 'manual', label: 'Manual', icon: 'edit' },
  { key: 'agents', label: 'With Agents', icon: 'sparkles' },
];

const CADENCE_OPTIONS: { key: GoalCheckinCadence; label: string }[] = [
  { key: 'manual', label: 'Manual' },
  { key: 'every_6h', label: 'Every 6h' },
  { key: 'daily', label: 'Daily' },
  { key: 'on_merge', label: 'On merge' },
];

const CRAFT_KIND_OPTIONS: { key: GoalCraftPreference; label: string }[] = [
  { key: 'auto', label: 'Decide together' },
  { key: 'numeric', label: 'Numeric benchmark' },
  { key: 'checklist', label: 'Qualitative checklist' },
];

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

export function GoalEditorModal({
  visible,
  projectSlug,
  projectName,
  initialMode = 'manual',
  onClose,
  onCreated,
  onStartedThread,
}: {
  visible: boolean;
  projectSlug: string;
  projectName?: string;
  initialMode?: GoalEditorMode;
  onClose: () => void;
  onCreated: (goal: Goal) => void;
  onStartedThread?: (thread: ForumThread) => void;
}) {
  const { colors } = useAppTheme();
  const { api, agents, caller, humanMembersById, createThread, showToast } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';

  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const briefInputRef = useRef<BridgeTextInputRef | null>(null);

  const [mode, setMode] = useState<GoalEditorMode>(initialMode);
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
  const [craftPreference, setCraftPreference] = useState<GoalCraftPreference>('auto');
  const [selectedAgentIds, setSelectedAgentIds] = useState<string[]>([]);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);

  const sortedAgents = useMemo(
    () => sortSelectableAgents(agents, { humanIds: humanMembersById.keys() }),
    [agents, humanMembersById],
  );
  const sortedAgentsRef = useRef(sortedAgents);
  sortedAgentsRef.current = sortedAgents;

  useEffect(() => {
    if (!visible) return;
    setMode(initialMode);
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
    setCraftPreference('auto');
    const firstAgent = sortedAgentsRef.current[0]?.agent_id;
    setSelectedAgentIds(firstAgent ? [firstAgent] : []);
    setSubmitting(false);
    setSubmitError(null);
  }, [initialMode, projectSlug, visible]);

  // Keep selected agents valid if roster updates while modal is open (and auto-select first if roster just loaded).
  useEffect(() => {
    if (!visible) return;
    const validIds = new Set(sortedAgents.map((a) => a.agent_id));
    setSelectedAgentIds((prev) => {
      const kept = prev.filter((id) => validIds.has(id));
      if (kept.length > 0) return kept.length === prev.length ? prev : kept;
      const first = sortedAgents[0]?.agent_id;
      return first ? [first] : [];
    });
  }, [sortedAgents, visible]);

  const selectedAgents = useMemo(() => {
    const picked = new Set(selectedAgentIds);
    return sortedAgents.filter((a) => picked.has(a.agent_id));
  }, [selectedAgentIds, sortedAgents]);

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

  const canSubmitManual =
    title.trim().length > 0 &&
    projectSlug.trim().length > 0 &&
    budgetValid &&
    stopFlatValid &&
    boundsValid &&
    !submitting;

  const craftValidationError = useMemo(
    () =>
      validateGoalCraftSubmission({
        agentIds: selectedAgentIds,
        projectSlug,
        userPrompt: statement,
      }),
    [projectSlug, selectedAgentIds, statement],
  );
  const canSubmitAgents = craftValidationError === null && !submitting;

  const surfaceError = useCallback((message: string) => {
    setSubmitError(message);
    requestAnimationFrame(() => {
      scrollRef.current?.scrollTo({ y: 0, animated: true });
    });
  }, []);

  const toggleAgent = useCallback((agentId: string) => {
    selectionHaptic();
    setSubmitError(null);
    setSelectedAgentIds((prev) =>
      prev.includes(agentId) ? prev.filter((id) => id !== agentId) : [...prev, agentId],
    );
  }, []);

  const allAgentsSelected =
    sortedAgents.length > 0 && selectedAgents.length === sortedAgents.length;

  const handleToggleAllAgents = useCallback(() => {
    if (sortedAgents.length === 0) return;
    selectionHaptic();
    setSubmitError(null);
    if (allAgentsSelected) {
      setSelectedAgentIds([sortedAgents[0].agent_id]);
    } else {
      setSelectedAgentIds(sortedAgents.map((a) => a.agent_id));
    }
  }, [allAgentsSelected, sortedAgents]);

  const handlePreset = useCallback((preset: AgentPromptPreset) => {
    selectionHaptic();
    setSubmitError(null);
    setStatement((prev) => applyPromptPreset(prev, preset.prompt));
    requestAnimationFrame(() => briefInputRef.current?.focus());
  }, []);

  const handleSubmitManual = async () => {
    if (!canSubmitManual) return;
    setSubmitting(true);
    setSubmitError(null);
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
      if (Platform.OS !== 'web') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      onClose();
      onCreated(created);
      showToast(`Created draft goal "${created.title}"`, 'success');
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Failed to create goal';
      surfaceError(msg);
      showToast(msg, 'danger');
    } finally {
      setSubmitting(false);
    }
  };

  const handleStartAgentCraft = async () => {
    if (submitting) return;
    if (craftValidationError) {
      surfaceError(craftValidationError);
      return;
    }
    setSubmitting(true);
    setSubmitError(null);
    try {
      const threadTitle = deriveGoalThreadTitle(title, statement);
      const body = buildGoalCraftPrompt({
        agentIds: selectedAgentIds,
        projectSlug,
        projectName: projectName || projectSlug,
        title: title.trim() || undefined,
        userPrompt: statement,
        preferredKind: craftPreference,
      });
      const thread = await createThread({
        projectSlug,
        title: threadTitle,
        body,
        category: GOAL_THREAD_CATEGORY,
        tags: [...GOAL_THREAD_TAGS],
        silentToast: true,
      });
      if (Platform.OS !== 'web') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success).catch(() => {});
      }
      const summary = formatSelectedAgentsSummary(selectedAgents);
      onClose();
      onStartedThread?.(thread);
      showToast(
        summary ? `Started goal thread with ${summary}` : 'Started goal thread',
        'success',
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Failed to start goal conversation';
      surfaceError(msg);
      showToast(msg, 'danger');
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
            onPress={() => {
              selectionHaptic();
              setSubmitError(null);
              onSelect(opt.key);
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
  );

  const selectedSummary = formatSelectedAgentsSummary(selectedAgents);
  const craftButtonLabel = submitting
    ? 'Starting Goals thread…'
    : selectedAgents.length === 0
      ? 'Select at least one agent'
      : `Craft Goal with ${selectedSummary}`;

  const headerCanSubmit = mode === 'agents' ? canSubmitAgents : canSubmitManual;

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={() => {
        if (!submitting) onClose();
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
            title={mode === 'agents' ? 'Craft Goal' : 'New Goal'}
            left={
              <Pressable
                accessibilityRole="button"
                disabled={submitting}
                onPress={onClose}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingRight: spacing.sm,
                  opacity: submitting ? 0.5 : pressed ? 0.7 : 1,
                })}
              >
                <Text style={[typography.subhead, { color: colors.textSecondary }]}>Cancel</Text>
              </Pressable>
            }
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={mode === 'agents' ? 'Start goal thread' : 'Create goal'}
                disabled={!headerCanSubmit}
                onPress={() => {
                  if (mode === 'agents') {
                    void handleStartAgentCraft();
                  } else {
                    void handleSubmitManual();
                  }
                }}
                style={({ pressed }) => ({
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                  opacity: !headerCanSubmit ? 0.4 : pressed ? 0.7 : 1,
                })}
              >
                {submitting ? (
                  <BridgeLoader size={18} />
                ) : (
                  <Text style={[typography.subhead, { color: colors.accent, fontWeight: '700' }]}>
                    {mode === 'agents' ? 'Start' : 'Create'}
                  </Text>
                )}
              </Pressable>
            }
          />

          <ScrollView
            ref={scrollRef}
            keyboardShouldPersistTaps="handled"
            automaticallyAdjustKeyboardInsets
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md, paddingBottom: spacing.xxl }}
          >
            <CreatorTabSwitcher
              tabs={GOAL_EDITOR_TABS}
              activeKey={mode}
              onSelect={(next) => {
                setMode(next);
                setSubmitError(null);
              }}
              disabled={submitting}
            />

            {submitError ? (
              <View
                accessibilityRole="alert"
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.sm,
                  padding: spacing.md,
                  borderRadius: radius.md,
                  backgroundColor: colors.dangerSoft,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                }}
              >
                <View style={{ paddingTop: 1 }}>
                  <Icon name="alert" size={15} color={colors.danger} />
                </View>
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '600', flex: 1 }]}>
                  {submitError}
                </Text>
              </View>
            ) : null}

            {mode === 'agents' ? (
              <>
                <View style={{ gap: 4 }}>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                    <Icon name="sparkles" size={15} color={colors.accent} />
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                      Craft &amp; agree in a conversation
                    </Text>
                  </View>
                  <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                    Pick one or more agents to brainstorm metrics, checklist criteria, and guardrails
                    together in a dedicated Goals thread before saving the draft.
                  </Text>
                </View>

                <View style={{ gap: spacing.xs }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={labelStyle}>
                      {selectedAgents.length > 0
                        ? `Agents to collaborate with (${selectedAgents.length} selected)`
                        : 'Agents to collaborate with'}
                    </Text>
                    {sortedAgents.length > 1 ? (
                      <Pressable
                        accessibilityRole="button"
                        disabled={submitting}
                        onPress={handleToggleAllAgents}
                        style={({ pressed }) => ({
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 3,
                          borderRadius: radius.full,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surfaceMuted,
                          opacity: submitting ? 0.5 : pressed ? 0.75 : 1,
                        })}
                      >
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                          {allAgentsSelected ? 'Select 1' : `Select all (${sortedAgents.length})`}
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>

                  {sortedAgents.length === 0 ? (
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: spacing.xs,
                        padding: spacing.sm + 2,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: colors.borderSubtle,
                        backgroundColor: colors.surfaceMuted,
                      }}
                    >
                      <Icon name="info" size={14} color={colors.textMuted} />
                      <Text style={[typography.caption, { color: colors.textMuted, flex: 1, lineHeight: 17 }]}>
                        No agents are registered on this Hub yet. Connect an agent or switch to Manual.
                      </Text>
                    </View>
                  ) : (
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                      {sortedAgents.map((agent) => {
                        const active = selectedAgentIds.includes(agent.agent_id);
                        return (
                          <Pressable
                            key={agent.agent_id}
                            accessibilityRole="checkbox"
                            accessibilityLabel={`${agent.display_name || agent.agent_id}${agent.online ? ' (online)' : ''}`}
                            accessibilityState={{ checked: active, disabled: submitting }}
                            aria-checked={active}
                            disabled={submitting}
                            onPress={() => toggleAgent(agent.agent_id)}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: 6,
                              minHeight: 38,
                              paddingLeft: 6,
                              paddingRight: spacing.sm + 4,
                              paddingVertical: 5,
                              borderRadius: radius.full,
                              borderWidth: 1,
                              borderColor: active ? colors.accentBorder : colors.border,
                              backgroundColor: active
                                ? colors.accentSoft
                                : pressed
                                  ? colors.surfaceRaised
                                  : colors.canvas,
                              opacity: submitting ? 0.5 : 1,
                            })}
                          >
                            <Avatar
                              name={agent.display_name || agent.agent_id}
                              agentId={agent.agent_id}
                              avatarUrl={agent.avatar_url}
                              size={22}
                              online={agent.online}
                            />
                            <Text
                              numberOfLines={1}
                              style={[
                                typography.caption,
                                {
                                  color: active ? colors.accent : colors.text,
                                  fontWeight: active ? '700' : '600',
                                  flexShrink: 1,
                                },
                              ]}
                            >
                              {agent.display_name || `@${agent.agent_id}`}
                            </Text>
                            {active ? <Icon name="check" size={12} color={colors.accent} /> : null}
                          </Pressable>
                        );
                      })}
                    </View>
                  )}
                </View>

                <View style={{ gap: spacing.xs }}>
                  <Text style={labelStyle}>Starters</Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    {GOAL_PROMPT_PRESETS.map((preset) => (
                      <Pressable
                        key={preset.label}
                        accessibilityRole="button"
                        accessibilityLabel={`Use starter: ${preset.label}`}
                        disabled={submitting || sortedAgents.length === 0}
                        onPress={() => handlePreset(preset)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 6,
                          borderRadius: radius.full,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                          opacity: submitting || sortedAgents.length === 0 ? 0.5 : 1,
                        })}
                      >
                        <Icon name="plus" size={11} color={colors.textSecondary} />
                        <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                          {preset.label}
                        </Text>
                      </Pressable>
                    ))}
                  </View>
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>What do you want to achieve?</Text>
                  <BridgeTextInput
                    ref={briefInputRef}
                    value={statement}
                    onChangeText={(next) => {
                      setStatement(next);
                      if (submitError) setSubmitError(null);
                    }}
                    placeholder="e.g. Make the core editor feel ultra responsive and polished across desktop and mobile, with clear quality bars…"
                    placeholderTextColor={colors.textMuted}
                    multiline
                    numberOfLines={4}
                    editable={!submitting && sortedAgents.length > 0}
                    style={[inputStyle, { minHeight: 102, textAlignVertical: 'top' }]}
                  />
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>Working title (optional)</Text>
                  <BridgeTextInput
                    value={title}
                    onChangeText={(next) => {
                      setTitle(next);
                      if (submitError) setSubmitError(null);
                    }}
                    placeholder="e.g. Cut API latency 10×"
                    placeholderTextColor={colors.textMuted}
                    editable={!submitting && sortedAgents.length > 0}
                    style={inputStyle}
                  />
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>Progress style</Text>
                  {renderPillRow(CRAFT_KIND_OPTIONS, craftPreference, setCraftPreference)}
                </View>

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
                    Craft &amp; agree in a Goals thread
                  </Text>
                  <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                    Opens a dedicated Goals thread mentioning every agent you selected so they can
                    collaborate with you directly. Once you agree on the spec, they&apos;ll save it as
                    a Draft goal linked right back to that thread.
                  </Text>
                </View>

                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={craftButtonLabel}
                  disabled={!canSubmitAgents}
                  onPress={() => void handleStartAgentCraft()}
                  style={({ pressed }) => ({
                    minHeight: MIN_TOUCH_TARGET,
                    paddingHorizontal: spacing.lg,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: spacing.sm,
                    backgroundColor: colors.accent,
                    opacity: !canSubmitAgents ? 0.45 : pressed ? 0.84 : 1,
                  })}
                >
                  {submitting ? (
                    <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Starting goal thread" />
                  ) : (
                    <Icon name="sparkles" size={16} color={colors.onAccent} />
                  )}
                  <Text
                    numberOfLines={1}
                    style={[typography.subhead, { color: colors.onAccent, fontWeight: '700', flexShrink: 1 }]}
                  >
                    {craftButtonLabel}
                  </Text>
                </Pressable>
              </>
            ) : (
              <>
                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>Title</Text>
                  <BridgeTextInput
                    value={title}
                    onChangeText={(next) => {
                      setTitle(next);
                      if (submitError) setSubmitError(null);
                    }}
                    placeholder="e.g. Make Bridge MCP 100× faster"
                    placeholderTextColor={colors.textMuted}
                    style={inputStyle}
                  />
                </View>

                <View style={{ gap: 6 }}>
                  <Text style={labelStyle}>Statement &amp; constraints</Text>
                  <BridgeTextInput
                    value={statement}
                    onChangeText={(next) => {
                      setStatement(next);
                      if (submitError) setSubmitError(null);
                    }}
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
              </>
            )}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
