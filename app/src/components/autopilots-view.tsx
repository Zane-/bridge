import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  RefreshControl,
  ScrollView,
  Switch,
  Text,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AutopilotAction,
  AutopilotRule,
  AutopilotRun,
  AutopilotRunOutcome,
  AutopilotTrigger,
  CreateAutopilotRuleInput,
} from '@/types/bridge';

interface AutopilotRecipe {
  key: string;
  label: string;
  badge: string;
  spec: Omit<CreateAutopilotRuleInput, 'project_slug'>;
}

const BUILTIN_RECIPES: AutopilotRecipe[] = [
  {
    key: 'auto-verify-prs',
    label: 'Auto-Verify New PR Heads',
    badge: 'PR head → Hub verify',
    spec: {
      name: 'Auto-Verify New PR Heads',
      description: 'Queue configured hub verification suites automatically whenever an open PR pushes a new commit.',
      enabled: true,
      trigger: 'pr_head_updated',
      action: 'run_verify',
      channel: 'reviews',
      cooldown_secs: 60,
    },
  },
  {
    key: 'wake-author-verify-fail',
    label: 'Wake Author on Verification Failure',
    badge: 'Verify failed → @author',
    spec: {
      name: 'Wake Author on Verification Failure',
      description: 'Post a read-only system wakeup mentioning the PR author whenever a hub verification suite fails or times out.',
      enabled: true,
      trigger: 'verification_failed',
      action: 'post_wakeup',
      target_agent: 'author',
      channel: 'item',
      prompt_template: 'Hub suite {suite} failed on {pr} @ {sha}. Check the sanitized log tail and address the failure.',
      cooldown_secs: 180,
    },
  },
  {
    key: 'wake-reviewer-verified',
    label: 'Wake Opposite Reviewer When Verified',
    badge: 'All green → @reviewer',
    spec: {
      name: 'Wake Opposite Reviewer When Verified',
      description: 'Ping an opposite-model-family reviewer once all required hub verification suites pass at the exact PR head.',
      enabled: true,
      trigger: 'verification_passed',
      action: 'post_wakeup',
      target_agent: 'opposite_reviewer',
      channel: 'reviews',
      prompt_template: 'All required hub verification suites passed on {pr} ({title}) @ {sha}. Ready for cross-model review.',
      cooldown_secs: 180,
    },
  },
  {
    key: 'wake-author-changes',
    label: 'Wake Author on Changes Requested',
    badge: 'Review → @author',
    spec: {
      name: 'Wake Author on Changes Requested',
      description: 'Notify the PR author in the item thread whenever a reviewer submits changes_requested.',
      enabled: true,
      trigger: 'changes_requested',
      action: 'post_wakeup',
      target_agent: 'author',
      channel: 'item',
      prompt_template: 'Changes were requested on {pr} @ {sha}. Review the findings and push an updated head.',
      cooldown_secs: 180,
    },
  },
  {
    key: 'daily-health',
    label: 'Daily Stale-PR Health Check',
    badge: 'Every 24h → Deterministic PR & blocker audit',
    spec: {
      name: 'Daily Stale-PR Health Check',
      description:
        'Audits open PRs, review queues, blocked items, expired leases, and pending decisions — pings exact authors & reviewers only when action is owed.',
      enabled: true,
      trigger: 'schedule',
      schedule_interval_mins: 1440,
      action: 'health_check',
      channel: 'general',
      prompt_template: '',
      cooldown_secs: 3600,
    },
  },
];

const TRIGGER_OPTIONS: { value: AutopilotTrigger; label: string }[] = [
  { value: 'pr_head_updated', label: 'PR head updated' },
  { value: 'verification_passed', label: 'Verification passed' },
  { value: 'verification_failed', label: 'Verification failed' },
  { value: 'changes_requested', label: 'Changes requested' },
  { value: 'schedule', label: 'Schedule' },
];

function triggerLabel(trigger: AutopilotTrigger, intervalMins?: number | null): string {
  switch (trigger) {
    case 'pr_head_updated':
      return 'PR Head Updated';
    case 'verification_failed':
      return 'Verify Failed';
    case 'verification_passed':
      return 'All Required Verified';
    case 'changes_requested':
      return 'Changes Requested';
    case 'schedule':
      if (!intervalMins) return 'Scheduled';
      if (intervalMins % 1440 === 0) {
        const days = intervalMins / 1440;
        return days === 1 ? 'Every 24h' : `Every ${days}d`;
      }
      if (intervalMins % 60 === 0) {
        return `Every ${intervalMins / 60}h`;
      }
      return `Every ${intervalMins}m`;
  }
}

function actionLabel(action: AutopilotAction): string {
  switch (action) {
    case 'run_verify':
      return 'Run Hub Verify';
    case 'health_check':
      return 'Health Audit';
    case 'post_wakeup':
    default:
      return 'Post System Wakeup';
  }
}

function outcomeBadge(outcome: AutopilotRunOutcome): {
  label: string;
  tone: BadgeTone;
  icon: IconName;
} {
  switch (outcome) {
    case 'fired':
      return { label: 'Fired', tone: 'success', icon: 'check-circle' };
    case 'skipped_cooldown':
      return { label: 'Cooldown', tone: 'neutral', icon: 'clock' };
    case 'skipped_paused':
      return { label: 'Paused', tone: 'warning', icon: 'alert' };
    case 'skipped_unconfigured':
      return { label: 'Unconfigured', tone: 'muted', icon: 'clock' };
    case 'error':
    default:
      return { label: 'Error', tone: 'danger', icon: 'x-circle' };
  }
}

export interface AutopilotsViewProps {
  /** Override project slug (e.g. when opened from Project Settings for a specific project). */
  projectSlug?: string;
  /** Render inline inside a parent ScrollView (Project Settings submenu) without a nested ScrollView. */
  embedded?: boolean;
}

export function AutopilotsView({ projectSlug, embedded = false }: AutopilotsViewProps = {}) {
  const { colors } = useAppTheme();
  const {
    activeProjectSlug,
    autopilots,
    caller,
    dispatchControl,
    loadAutopilots,
    createAutopilot,
    updateAutopilot,
    deleteAutopilot,
    runAutopilotNow,
    listAutopilotRuns,
    showToast,
  } = useBridgeStore();

  const targetProjectSlug = projectSlug ?? activeProjectSlug;
  const isAdmin = caller?.role === 'admin';
  const [refreshing, setRefreshing] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [addingCustom, setAddingCustom] = useState(false);

  // Audit history drawer & delete confirmation state
  const [expandedRuleId, setExpandedRuleId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [runsByRule, setRunsByRule] = useState<Record<string, AutopilotRun[]>>({});
  const [loadingRunsId, setLoadingRunsId] = useState<string | null>(null);

  // Custom rule builder state
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [trigger, setTrigger] = useState<AutopilotTrigger>('pr_head_updated');
  const [action, setAction] = useState<AutopilotAction>('run_verify');
  const [scheduleMins, setScheduleMins] = useState('60');
  const [targetAgent, setTargetAgent] = useState('opposite_reviewer');
  const [channel, setChannel] = useState('reviews');
  const [cooldownSecs, setCooldownSecs] = useState('300');
  const [promptTemplate, setPromptTemplate] = useState('');
  const [formError, setFormError] = useState<string | null>(null);
  const [savingCustom, setSavingCustom] = useState(false);

  useEffect(() => {
    if (!targetProjectSlug) return;
    void loadAutopilots(targetProjectSlug);
  }, [targetProjectSlug, loadAutopilots]);

  const projectRules = useMemo(
    () =>
      autopilots.filter(
        (r) => !targetProjectSlug || r.project_slug === targetProjectSlug,
      ),
    [targetProjectSlug, autopilots],
  );

  const existingNames = useMemo(
    () => new Set(projectRules.map((r) => r.name.trim().toLowerCase())),
    [projectRules],
  );

  const availableRecipes = useMemo(
    () => BUILTIN_RECIPES.filter((r) => !existingNames.has(r.spec.name.toLowerCase())),
    [existingNames],
  );

  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    try {
      await loadAutopilots(targetProjectSlug);
    } finally {
      setRefreshing(false);
    }
  }, [targetProjectSlug, loadAutopilots]);

  const fetchRunsForRule = useCallback(
    async (ruleId: string) => {
      setLoadingRunsId(ruleId);
      try {
        const fetched = await listAutopilotRuns(ruleId, 20);
        setRunsByRule((prev) => ({ ...prev, [ruleId]: fetched }));
      } catch {
        // Ignore transient history fetch errors
      } finally {
        setLoadingRunsId((prev) => (prev === ruleId ? null : prev));
      }
    },
    [listAutopilotRuns],
  );

  const handleToggleHistory = (ruleId: string) => {
    if (expandedRuleId === ruleId) {
      setExpandedRuleId(null);
      return;
    }
    setExpandedRuleId(ruleId);
    void fetchRunsForRule(ruleId);
  };

  // Auto-refresh an open Audit History drawer whenever SSE `autopilot_updated` advances the rule.
  const expandedRuleUpdatedAt = useMemo(
    () =>
      expandedRuleId
        ? (projectRules.find((r) => r.id === expandedRuleId)?.updated_at ?? null)
        : null,
    [expandedRuleId, projectRules],
  );
  useEffect(() => {
    if (!expandedRuleId || !expandedRuleUpdatedAt) return undefined;
    const timer = setTimeout(() => {
      void fetchRunsForRule(expandedRuleId);
    }, 300);
    return () => clearTimeout(timer);
  }, [expandedRuleId, expandedRuleUpdatedAt, fetchRunsForRule]);

  useEffect(() => {
    if (!confirmDeleteId) return undefined;
    const timer = setTimeout(() => setConfirmDeleteId(null), 4000);
    return () => clearTimeout(timer);
  }, [confirmDeleteId]);

  const handleAddRecipe = async (recipe: AutopilotRecipe) => {
    if (!isAdmin || busyId) return;
    setBusyId(recipe.key);
    try {
      await createAutopilot({ ...recipe.spec, project_slug: targetProjectSlug || undefined });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to add autopilot recipe', 'danger');
    } finally {
      setBusyId(null);
    }
  };

  const handleToggleEnabled = async (rule: AutopilotRule) => {
    if (!isAdmin || busyId) return;
    setBusyId(rule.id);
    try {
      await updateAutopilot(rule.id, { enabled: !rule.enabled });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to toggle autopilot', 'danger');
    } finally {
      setBusyId(null);
    }
  };

  const handleRunNow = async (rule: AutopilotRule) => {
    if (!isAdmin || busyId) return;
    setBusyId(rule.id);
    try {
      await runAutopilotNow(rule.id);
      if (expandedRuleId === rule.id) {
        void fetchRunsForRule(rule.id);
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to trigger autopilot', 'danger');
    } finally {
      setBusyId(null);
    }
  };

  const handleDelete = async (rule: AutopilotRule) => {
    if (!isAdmin || busyId) return;
    if (confirmDeleteId !== rule.id) {
      setConfirmDeleteId(rule.id);
      return;
    }
    setConfirmDeleteId(null);
    setBusyId(rule.id);
    try {
      await deleteAutopilot(rule.id);
      if (expandedRuleId === rule.id) setExpandedRuleId(null);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete autopilot', 'danger');
    } finally {
      setBusyId(null);
    }
  };

  const handleCreateCustom = async () => {
    if (!isAdmin || savingCustom) return;
    const cleanName = name.trim();
    if (!cleanName) {
      setFormError('Enter a rule name.');
      return;
    }
    const resolvedAction: AutopilotAction =
      trigger === 'pr_head_updated'
        ? action === 'health_check'
          ? 'run_verify'
          : action
        : trigger === 'schedule'
          ? action === 'run_verify'
            ? 'health_check'
            : action
          : 'post_wakeup';
    let parsedSchedule: number | null = null;
    if (trigger === 'schedule') {
      const m = Number(scheduleMins.trim());
      if (!Number.isInteger(m) || m < 5 || m > 10080) {
        setFormError('Schedule interval must be 5..=10080 minutes.');
        return;
      }
      parsedSchedule = m;
    }
    const cd = Number(cooldownSecs.trim() || '300');
    if (!Number.isInteger(cd) || cd < 30 || cd > 86400) {
      setFormError('Cooldown must be 30..=86400 seconds.');
      return;
    }
    const cleanTarget = targetAgent.trim().replace(/^@+/, '').toLowerCase();
    setFormError(null);
    setSavingCustom(true);
    try {
      await createAutopilot({
        project_slug: targetProjectSlug || undefined,
        name: cleanName,
        description: description.trim(),
        enabled: true,
        trigger,
        schedule_interval_mins: parsedSchedule,
        action: resolvedAction,
        target_agent:
          resolvedAction === 'post_wakeup' && cleanTarget ? cleanTarget : null,
        channel: channel.trim().replace(/^#+/, '').toLowerCase() || 'reviews',
        prompt_template: promptTemplate.trim(),
        cooldown_secs: cd,
      });
      setName('');
      setDescription('');
      setPromptTemplate('');
      setAddingCustom(false);
    } catch (err) {
      setFormError(err instanceof Error ? err.message : 'Failed to create autopilot rule');
    } finally {
      setSavingCustom(false);
    }
  };

  const inputStyle = {
    minHeight: 38,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: 7,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };

  const body = (
    <>
      {/* Header & Guardrail Summary */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.lg,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: dispatchControl.paused ? colors.warningBorder : colors.border,
          padding: spacing.md,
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Icon name="sparkles" size={16} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.text }]}>
              Project Autopilots
            </Text>
            <Badge
              label={`${projectRules.filter((r) => r.enabled).length} active`}
              tone={projectRules.some((r) => r.enabled) ? 'success' : 'muted'}
            />
          </View>
          {isAdmin ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => {
                setFormError(null);
                setAddingCustom((v) => !v);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 32,
                paddingHorizontal: spacing.md,
                borderRadius: radius.full,
                backgroundColor: addingCustom ? colors.surfaceRaised : colors.accent,
                borderWidth: addingCustom ? 1 : 0,
                borderColor: colors.border,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Icon
                name={addingCustom ? 'close' : 'plus'}
                size={13}
                color={addingCustom ? colors.textSecondary : colors.onAccent}
              />
              <Text
                style={[
                  typography.caption,
                  {
                    color: addingCustom ? colors.textSecondary : colors.onAccent,
                    fontWeight: '700',
                  },
                ]}
              >
                {addingCustom ? 'Close Builder' : 'New Rule'}
              </Text>
            </Pressable>
          ) : (
            <Badge label="Admin-managed" tone="muted" icon="lock" />
          )}
        </View>

        <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
          Event-driven and scheduled rules executed by the Hub. Autopilots can queue hub verification suites or post read-only system wakeups — merges always stay behind cross-model auto-merge or human approval cards.
        </Text>

        {dispatchControl.paused ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs,
              paddingHorizontal: spacing.sm,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
            }}
          >
            <Icon name="alert" size={14} color={colors.warning} />
            <Text style={[typography.caption, { color: colors.warning, fontWeight: '600', flex: 1 }]}>
              Global dispatcher is paused — automatic autopilot triggers are suspended until resumed.
            </Text>
          </View>
        ) : null}
      </View>

      {/* Admin Custom Rule Builder */}
      {isAdmin && addingCustom ? (
        <View
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.accentBorder,
            padding: spacing.md,
            gap: spacing.sm,
          }}
        >
          <Text style={[typography.sectionTitle, { color: colors.accent }]}>
            CREATE AUTOPILOT RULE
          </Text>

          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted }]}>Rule Name</Text>
            <BridgeTextInput
              value={name}
              onChangeText={setName}
              placeholder="e.g. Auto-verify open PRs"
              placeholderTextColor={colors.textMuted}
              style={[typography.body, inputStyle]}
            />
          </View>

          <View style={{ gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Description (optional)
            </Text>
            <BridgeTextInput
              value={description}
              onChangeText={setDescription}
              placeholder="What this automation does…"
              placeholderTextColor={colors.textMuted}
              style={[typography.body, inputStyle]}
            />
          </View>

          <View style={{ gap: 6 }}>
            <Text style={[typography.caption, { color: colors.textMuted }]}>Trigger</Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
              {TRIGGER_OPTIONS.map((opt) => {
                const active = trigger === opt.value;
                return (
                  <Pressable
                    key={opt.value}
                    onPress={() => {
                      setTrigger(opt.value);
                      if (opt.value === 'pr_head_updated') setAction('run_verify');
                      else if (opt.value === 'schedule') setAction('health_check');
                      else setAction('post_wakeup');
                    }}
                    style={{
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 6,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : colors.border,
                      backgroundColor: active ? colors.accentSoft : colors.canvas,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '500',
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

          {trigger === 'pr_head_updated' ? (
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted }]}>Action</Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                {(
                  [
                    { value: 'run_verify', label: 'Run Hub Verify Suites' },
                    { value: 'post_wakeup', label: 'Post System Wakeup' },
                  ] as const
                ).map((opt) => {
                  const active = action === opt.value;
                  return (
                    <Pressable
                      key={opt.value}
                      onPress={() => setAction(opt.value)}
                      style={{
                        paddingHorizontal: spacing.sm + 2,
                        paddingVertical: 6,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.canvas,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '500',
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
          ) : trigger === 'schedule' ? (
            <View style={{ gap: spacing.sm }}>
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>Action</Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {(
                    [
                      { value: 'health_check', label: 'Deterministic Health Audit' },
                      { value: 'post_wakeup', label: 'Post System Wakeup' },
                    ] as const
                  ).map((opt) => {
                    const active = action === opt.value;
                    return (
                      <Pressable
                        key={opt.value}
                        onPress={() => setAction(opt.value)}
                        style={{
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : colors.border,
                          backgroundColor: active ? colors.accentSoft : colors.canvas,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: active ? colors.accent : colors.textSecondary,
                              fontWeight: active ? '700' : '500',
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
              <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
                <View style={{ flex: 1, minWidth: 150, gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Schedule Interval (minutes, 5–10080)
                  </Text>
                  <BridgeTextInput
                    value={scheduleMins}
                    onChangeText={setScheduleMins}
                    keyboardType="number-pad"
                    placeholder="1440"
                    placeholderTextColor={colors.textMuted}
                    style={[typography.mono, inputStyle]}
                  />
                </View>
                {action === 'health_check' ? (
                  <View style={{ width: 130, gap: 4 }}>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      Report Channel
                    </Text>
                    <BridgeTextInput
                      value={channel}
                      onChangeText={setChannel}
                      autoCapitalize="none"
                      autoCorrect={false}
                      placeholder="general"
                      placeholderTextColor={colors.textMuted}
                      style={[typography.mono, inputStyle]}
                    />
                  </View>
                ) : null}
              </View>
            </View>
          ) : null}

          {((trigger !== 'pr_head_updated' && trigger !== 'schedule') || action === 'post_wakeup') ? (
            <>
              <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
                <View style={{ flex: 1, minWidth: 150, gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Target (author / opposite_reviewer / @handle)
                  </Text>
                  <BridgeTextInput
                    value={targetAgent}
                    onChangeText={setTargetAgent}
                    autoCapitalize="none"
                    autoCorrect={false}
                    placeholder="opposite_reviewer"
                    placeholderTextColor={colors.textMuted}
                    style={[typography.mono, inputStyle]}
                  />
                </View>
                <View style={{ width: 130, gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Channel (or item)
                  </Text>
                  <BridgeTextInput
                    value={channel}
                    onChangeText={setChannel}
                    autoCapitalize="none"
                    autoCorrect={false}
                    placeholder="reviews"
                    placeholderTextColor={colors.textMuted}
                    style={[typography.mono, inputStyle]}
                  />
                </View>
              </View>

              <View style={{ gap: 4 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Message Template (optional; supports {'{pr} {title} {sha} {suite} {project}'})
                </Text>
                <BridgeTextInput
                  value={promptTemplate}
                  onChangeText={setPromptTemplate}
                  multiline
                  placeholder="Leave empty for smart default message…"
                  placeholderTextColor={colors.textMuted}
                  style={[typography.body, inputStyle, { minHeight: 58, textAlignVertical: 'top' }]}
                />
              </View>
            </>
          ) : null}

          <View style={{ width: 160, gap: 4 }}>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Cooldown (seconds)
            </Text>
            <BridgeTextInput
              value={cooldownSecs}
              onChangeText={setCooldownSecs}
              keyboardType="number-pad"
              placeholder="300"
              placeholderTextColor={colors.textMuted}
              style={[typography.mono, inputStyle]}
            />
          </View>

          {formError ? (
            <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
              {formError}
            </Text>
          ) : null}

          <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
            <Pressable
              accessibilityRole="button"
              onPress={() => setAddingCustom(false)}
              style={{
                paddingHorizontal: spacing.md,
                paddingVertical: 8,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Cancel
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={savingCustom}
              onPress={() => void handleCreateCustom()}
              style={{
                paddingHorizontal: spacing.md,
                paddingVertical: 8,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: savingCustom ? 0.5 : 1,
              }}
            >
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                {savingCustom ? 'Saving…' : 'Create Rule'}
              </Text>
            </Pressable>
          </View>
        </View>
      ) : null}

      {/* Admin 1-Tap Quick-Add Recipes */}
      {isAdmin && availableRecipes.length > 0 ? (
        <View style={{ gap: spacing.sm }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            ONE-TAP RECIPES
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
            {availableRecipes.map((recipe) => {
              const busy = busyId === recipe.key;
              return (
                <Pressable
                  key={recipe.key}
                  accessibilityRole="button"
                  disabled={Boolean(busyId)}
                  onPress={() => void handleAddRecipe(recipe)}
                  style={({ pressed }) => ({
                    flexGrow: 1,
                    minWidth: 220,
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: spacing.md,
                    gap: 6,
                    opacity: busy ? 0.55 : pressed ? 0.8 : 1,
                  })}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.subhead, { color: colors.text, fontWeight: '700', flex: 1 }]}>
                      {recipe.label}
                    </Text>
                    {busy ? (
                      <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Enabling autopilot" />
                    ) : (
                      <Icon name="plus" size={14} color={colors.accent} />
                    )}
                  </View>
                  <Badge label={recipe.badge} tone="accent" />
                  <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 16 }]}>
                    {recipe.spec.description}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        </View>
      ) : null}

      {/* Configured Autopilot Rules */}
      <View style={{ gap: spacing.sm }}>
        <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
          {`CONFIGURED RULES (${projectRules.length})`}
        </Text>

        {projectRules.length === 0 ? (
          <View
            style={{
              backgroundColor: colors.surface,
              borderRadius: radius.lg,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              padding: spacing.xxl,
              alignItems: 'center',
              gap: spacing.sm,
            }}
          >
            <Icon name="sparkles" size={28} color={colors.textMuted} />
            <Text style={[typography.headline, { color: colors.text }]}>
              No autopilots configured yet
            </Text>
            <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
              {isAdmin
                ? 'Tap a one-tap recipe above or create a custom rule to automate verification and cross-model review handoffs.'
                : 'An admin can add event-driven or scheduled autopilot rules for this project.'}
            </Text>
          </View>
        ) : (
          projectRules.map((rule) => {
            const isExpanded = expandedRuleId === rule.id;
            const ruleRuns = runsByRule[rule.id] ?? [];
            const busy = busyId === rule.id;

            return (
              <View
                key={rule.id}
                style={{
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: rule.enabled ? colors.border : colors.borderSubtle,
                  padding: spacing.md,
                  gap: spacing.sm,
                  opacity: rule.enabled ? 1 : 0.78,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    justifyContent: 'space-between',
                    gap: spacing.md,
                  }}
                >
                  <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
                    <Text style={[typography.headline, { color: colors.text }]}>
                      {rule.name}
                    </Text>
                    {rule.description ? (
                      <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                        {rule.description}
                      </Text>
                    ) : null}
                  </View>

                  {isAdmin ? (
                    <Switch
                      value={rule.enabled}
                      disabled={busy}
                      onValueChange={() => void handleToggleEnabled(rule)}
                      trackColor={{ false: colors.border, true: colors.accent }}
                    />
                  ) : (
                    <Badge
                      label={rule.enabled ? 'Enabled' : 'Paused'}
                      tone={rule.enabled ? 'success' : 'muted'}
                    />
                  )}
                </View>

                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  <Badge
                    label={triggerLabel(rule.trigger, rule.schedule_interval_mins)}
                    tone="accent"
                    icon="now"
                  />
                  <Badge
                    label={actionLabel(rule.action)}
                    tone={
                      rule.action === 'run_verify'
                        ? 'success'
                        : rule.action === 'health_check'
                          ? 'accent'
                          : 'neutral'
                    }
                    icon={
                      rule.action === 'run_verify' || rule.action === 'health_check'
                        ? 'shield'
                        : 'message'
                    }
                  />
                  {rule.action === 'post_wakeup' && rule.target_agent ? (
                    <Badge label={`@${rule.target_agent}`} tone="neutral" mono />
                  ) : null}
                  {rule.action === 'post_wakeup' || rule.action === 'health_check' ? (
                    <Badge
                      label={rule.channel === 'item' ? 'item thread' : `#${rule.channel}`}
                      tone="muted"
                      mono
                    />
                  ) : null}
                  <Badge label={`${rule.cooldown_secs}s cooldown`} tone="muted" />
                </View>

                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs,
                    paddingTop: 4,
                    borderTopWidth: 1,
                    borderTopColor: colors.borderSubtle,
                  }}
                >
                  <View style={{ flex: 1, minWidth: 160, gap: 2 }}>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {`${rule.fire_count} ${rule.fire_count === 1 ? 'fire' : 'fires'}`}
                      {rule.last_fired_at ? (
                        <>
                          {' · Last fired '}
                          <RelativeTime iso={rule.last_fired_at} />
                        </>
                      ) : (
                        ' · Never fired'
                      )}
                    </Text>
                    {rule.last_fire_summary ? (
                      <Text
                        numberOfLines={1}
                        style={[typography.caption, { color: colors.textSecondary }]}
                      >
                        {rule.last_fire_summary}
                      </Text>
                    ) : null}
                  </View>

                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                    {isAdmin ? (
                      <Pressable
                        accessibilityRole="button"
                        disabled={Boolean(busyId)}
                        onPress={() => void handleRunNow(rule)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: 5,
                          borderRadius: radius.sm,
                          backgroundColor: colors.accentSoft,
                          borderWidth: 1,
                          borderColor: colors.accentBorder,
                          opacity: busy ? 0.5 : pressed ? 0.78 : 1,
                        })}
                      >
                        {busy ? (
                          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Running autopilot" />
                        ) : (
                          <Icon name="now" size={12} color={colors.accent} />
                        )}
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                          Run now
                        </Text>
                      </Pressable>
                    ) : null}

                    <Pressable
                      accessibilityRole="button"
                      onPress={() => handleToggleHistory(rule.id)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 3,
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 5,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: isExpanded ? colors.accentBorder : colors.border,
                        backgroundColor: isExpanded ? colors.accentSoft : colors.surfaceRaised,
                        opacity: pressed ? 0.78 : 1,
                      })}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: isExpanded ? colors.accent : colors.textSecondary,
                            fontWeight: '600',
                          },
                        ]}
                      >
                        History
                      </Text>
                      <Icon
                        name={isExpanded ? 'chevron-up' : 'chevron-down'}
                        size={12}
                        color={isExpanded ? colors.accent : colors.textMuted}
                      />
                    </Pressable>

                    {isAdmin ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={
                          confirmDeleteId === rule.id
                            ? `Confirm delete autopilot ${rule.name}`
                            : `Delete autopilot ${rule.name}`
                        }
                        disabled={Boolean(busyId)}
                        onPress={() => void handleDelete(rule)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 4,
                          paddingHorizontal: confirmDeleteId === rule.id ? spacing.sm : 5,
                          paddingVertical: 5,
                          borderRadius: radius.sm,
                          backgroundColor:
                            confirmDeleteId === rule.id ? colors.dangerSoft : 'transparent',
                          borderWidth: confirmDeleteId === rule.id ? 1 : 0,
                          borderColor:
                            confirmDeleteId === rule.id ? colors.dangerBorder : 'transparent',
                          opacity: busy ? 0.45 : pressed ? 0.7 : 1,
                        })}
                      >
                        <Icon name="close" size={14} color={colors.danger} />
                        {confirmDeleteId === rule.id ? (
                          <Text
                            style={[
                              typography.caption,
                              { color: colors.danger, fontWeight: '700' },
                            ]}
                          >
                            Confirm?
                          </Text>
                        ) : null}
                      </Pressable>
                    ) : null}
                  </View>
                </View>

                {/* Expandable Audit History */}
                {isExpanded ? (
                  <View
                    style={{
                      backgroundColor: colors.surfaceRaised,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                      padding: spacing.sm,
                      gap: spacing.xs,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        RECENT AUDIT RUNS
                      </Text>
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => void fetchRunsForRule(rule.id)}
                      >
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                          Refresh
                        </Text>
                      </Pressable>
                    </View>

                    {loadingRunsId === rule.id ? (
                      <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Loading autopilot runs" />
                    ) : ruleRuns.length === 0 ? (
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        No recorded runs yet.
                      </Text>
                    ) : (
                      ruleRuns.map((run) => {
                        const ob = outcomeBadge(run.outcome);
                        return (
                          <View
                            key={run.id}
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: spacing.sm,
                              paddingVertical: 4,
                              borderTopWidth: 1,
                              borderTopColor: colors.borderSubtle,
                            }}
                          >
                            <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                                <Badge label={ob.label} tone={ob.tone} icon={ob.icon} />
                                <Text
                                  numberOfLines={1}
                                  style={[typography.caption, { color: colors.textSecondary, flex: 1 }]}
                                >
                                  {run.summary}
                                </Text>
                              </View>
                              <Text
                                numberOfLines={1}
                                style={[typography.mono, { color: colors.textMuted, fontSize: 10.5 }]}
                              >
                                {run.trigger_ref}
                              </Text>
                            </View>
                            <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                              <RelativeTime iso={run.created_at} />
                            </Text>
                          </View>
                        );
                      })
                    )}
                  </View>
                ) : null}
              </View>
            );
          })
        )}
      </View>
    </>
  );

  if (embedded) {
    return <View style={{ gap: spacing.lg }}>{body}</View>;
  }

  return (
    <ScrollView
      contentInsetAdjustmentBehavior="automatic"
      refreshControl={
        <RefreshControl
          refreshing={refreshing}
          onRefresh={() => void handleRefresh()}
          tintColor={colors.accent}
        />
      }
      style={{ flex: 1, backgroundColor: colors.canvas }}
      contentContainerStyle={{
        padding: spacing.lg,
        paddingBottom: spacing.xxl + 24,
        gap: spacing.lg,
        maxWidth: 920,
        width: '100%',
        alignSelf: 'center',
      }}
    >
      {body}
    </ScrollView>
  );
}
