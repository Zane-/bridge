import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Pressable,
  Text,
  View,
} from 'react-native';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { Icon, type IconName } from '@/components/icon';
import { RelativeTime } from '@/components/relative-time';
import {
  AgentPromptCreator,
  CreatorTabSwitcher,
  type CreatorTab,
} from '@/components/settings/agent-prompt-creator';
import {
  AGENT_PROMPT_CHANNEL,
  AUTOPILOT_MCP_TOOLS,
  AUTOPILOT_PROMPT_PRESETS,
  buildAutopilotAgentPrompt,
} from '@/lib/agent-prompt-creators';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AgentPresence,
  AutopilotAction,
  AutopilotRecipe,
  AutopilotRule,
  AutopilotRun,
  AutopilotRunOutcome,
  AutopilotTrigger,
  ToolchainPreset,
} from '@/types/bridge';

const TOOLCHAIN_LABELS: Record<ToolchainPreset, string> = {
  rust: 'Rust',
  node: 'Node / TS',
  python: 'Python',
  swift_ios: 'Swift / iOS',
  go: 'Go',
};

const ALL_TOOLCHAINS: readonly ToolchainPreset[] = ['rust', 'node', 'python', 'swift_ios', 'go'];

type AutopilotCreatorTab = 'manual' | 'agent';

const CREATOR_TABS: readonly CreatorTab<AutopilotCreatorTab>[] = [
  { key: 'manual', label: 'Manual', icon: 'edit' },
  { key: 'agent', label: 'With Agent', icon: 'sparkles' },
];

function parseCacheToolchainFilter(promptTemplate?: string | null): ToolchainPreset | null {
  if (!promptTemplate) return null;
  for (const token of promptTemplate.split(/[\s,;]+/)) {
    const raw = token.startsWith('toolchain=')
      ? token.slice('toolchain='.length)
      : token.startsWith('language=')
        ? token.slice('language='.length)
        : null;
    if (raw && (ALL_TOOLCHAINS as readonly string[]).includes(raw.toLowerCase())) {
      return raw.toLowerCase() as ToolchainPreset;
    }
  }
  return null;
}

const FALLBACK_RECIPES: AutopilotRecipe[] = [
  {
    key: 'cleanup-worktrees',
    label: 'Auto-Clean Stale Worktrees',
    badge: 'Every 2h → Prune merged & review worktrees',
    category: 'maintenance',
    toolchain: null,
    recommended_for_onboarding: true,
    spec: {
      name: 'Auto-Clean Stale Worktrees',
      description:
        'Deterministically removes clean, idle merged/squash-merged/closed ephemeral worktrees and detached review/sync checkouts, then prunes git metadata.',
      enabled: true,
      trigger: 'schedule',
      schedule_interval_mins: 120,
      action: 'cleanup_worktrees',
      channel: 'general',
      prompt_template: '',
      cooldown_secs: 1800,
    },
  },
  {
    key: 'auto-verify-prs',
    label: 'Auto-Verify New PR Heads',
    badge: 'PR head → Hub verify',
    category: 'workflow',
    toolchain: null,
    recommended_for_onboarding: false,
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
    category: 'workflow',
    toolchain: null,
    recommended_for_onboarding: false,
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
    category: 'workflow',
    toolchain: null,
    recommended_for_onboarding: false,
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
    key: 'wake-author-ci-fail',
    label: 'Wake Author on GitHub CI Failure',
    badge: 'CI failed → @author',
    category: 'workflow',
    toolchain: null,
    recommended_for_onboarding: false,
    spec: {
      name: 'Wake Author on GitHub CI Failure',
      description:
        'Notify the PR author in the item thread whenever GitHub CI checks transition to a failing state.',
      enabled: true,
      trigger: 'checks_failed',
      action: 'post_wakeup',
      target_agent: 'author',
      channel: 'item',
      prompt_template:
        'GitHub CI checks failed on {pr} ({title}) @ {sha}. Inspect the failing checks and push a fix.\n{details}',
      cooldown_secs: 120,
    },
  },
  {
    key: 'auto-merge-ci-green',
    label: 'Auto-Merge When GitHub CI Passes',
    badge: 'CI green → Auto-Merge',
    category: 'workflow',
    toolchain: null,
    recommended_for_onboarding: false,
    spec: {
      name: 'Auto-Merge When GitHub CI Passes',
      description:
        'Attempt hub-executed auto-merge when GitHub CI passes on an open PR — enforcing cross-model approval, live green CI, conflict-free, goal, delegation, and global pause gates.',
      enabled: true,
      trigger: 'checks_passed',
      action: 'auto_merge',
      channel: 'merges',
      cooldown_secs: 60,
    },
  },
  {
    key: 'wake-author-changes',
    label: 'Wake Author on Changes Requested',
    badge: 'Review → @author',
    category: 'workflow',
    toolchain: null,
    recommended_for_onboarding: false,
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
    category: 'workflow',
    toolchain: null,
    recommended_for_onboarding: false,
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
  { value: 'checks_passed', label: 'GitHub CI passed' },
  { value: 'checks_failed', label: 'GitHub CI failed' },
  { value: 'verification_passed', label: 'Verification passed' },
  { value: 'verification_failed', label: 'Verification failed' },
  { value: 'changes_requested', label: 'Changes requested' },
  { value: 'schedule', label: 'Schedule' },
];

const ACTION_PICKER_LABELS: Record<AutopilotAction, string> = {
  run_verify: 'Run Hub Verify Suites',
  post_wakeup: 'Post System Wakeup',
  health_check: 'Deterministic Health Audit',
  auto_merge: 'Auto-Merge PR',
  cleanup_worktrees: 'Cleanup Stale Worktrees',
  cleanup_caches: 'Cleanup Language Caches',
};

function allowedActionsForTrigger(trigger: AutopilotTrigger): readonly AutopilotAction[] {
  switch (trigger) {
    case 'pr_head_updated':
      return ['run_verify', 'post_wakeup', 'auto_merge'];
    case 'checks_passed':
      return ['auto_merge', 'post_wakeup'];
    case 'verification_passed':
      return ['post_wakeup', 'auto_merge'];
    case 'schedule':
      return ['cleanup_worktrees', 'cleanup_caches', 'health_check', 'post_wakeup'];
    case 'checks_failed':
    case 'verification_failed':
    case 'changes_requested':
      return ['post_wakeup'];
  }
}

function defaultActionForTrigger(trigger: AutopilotTrigger): AutopilotAction {
  return allowedActionsForTrigger(trigger)[0] ?? 'post_wakeup';
}

function resolveActionForTrigger(
  trigger: AutopilotTrigger,
  action: AutopilotAction,
): AutopilotAction {
  const allowed = allowedActionsForTrigger(trigger);
  return allowed.includes(action) ? action : defaultActionForTrigger(trigger);
}

function triggerLabel(trigger: AutopilotTrigger, intervalMins?: number | null): string {
  switch (trigger) {
    case 'pr_head_updated':
      return 'PR Head Updated';
    case 'checks_failed':
      return 'GitHub CI failed';
    case 'checks_passed':
      return 'GitHub CI passed';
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
    case 'auto_merge':
      return 'Auto-Merge PR';
    case 'health_check':
      return 'Health Audit';
    case 'cleanup_worktrees':
      return 'Cleanup Worktrees';
    case 'cleanup_caches':
      return 'Cleanup Caches';
    case 'post_wakeup':
      return 'Post System Wakeup';
  }
}

function actionBadgeMeta(action: AutopilotAction): { tone: BadgeTone; icon: IconName } {
  switch (action) {
    case 'run_verify':
      return { tone: 'success', icon: 'shield' };
    case 'auto_merge':
      return { tone: 'success', icon: 'code-branch' };
    case 'health_check':
      return { tone: 'accent', icon: 'shield' };
    case 'cleanup_worktrees':
      return { tone: 'accent', icon: 'code-branch' };
    case 'cleanup_caches':
      return { tone: 'accent', icon: 'trash' };
    case 'post_wakeup':
      return { tone: 'neutral', icon: 'message' };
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
  const router = useRouter();
  const {
    api,
    activeProjectSlug,
    projects,
    autopilots,
    caller,
    dispatchControl,
    loadAutopilots,
    loadAutopilotRecipes,
    onboardAutopilots,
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
  const [creatorTab, setCreatorTab] = useState<AutopilotCreatorTab>('manual');
  const [catalogRecipes, setCatalogRecipes] = useState<AutopilotRecipe[]>(FALLBACK_RECIPES);
  const [detectedToolchains, setDetectedToolchains] = useState<ToolchainPreset[]>([]);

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
  const [cacheToolchain, setCacheToolchain] = useState<ToolchainPreset | 'all'>('all');
  const [formError, setFormError] = useState<string | null>(null);
  const [savingCustom, setSavingCustom] = useState(false);

  useEffect(() => {
    setCreatorTab('manual');
  }, [targetProjectSlug]);

  useEffect(() => {
    if (!targetProjectSlug) return;
    let active = true;
    void loadAutopilots(targetProjectSlug);
    void loadAutopilotRecipes(targetProjectSlug).then((catalog) => {
      if (!active) return;
      if (catalog && catalog.recipes.length > 0) {
        setCatalogRecipes(catalog.recipes);
        setDetectedToolchains(catalog.toolchains);
      } else {
        setCatalogRecipes(FALLBACK_RECIPES);
        setDetectedToolchains([]);
      }
    });
    return () => {
      active = false;
    };
  }, [targetProjectSlug, loadAutopilots, loadAutopilotRecipes]);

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
    () => catalogRecipes.filter((r) => !existingNames.has(r.spec.name.toLowerCase())),
    [catalogRecipes, existingNames],
  );

  const pendingOnboardingCount = useMemo(
    () => availableRecipes.filter((r) => r.recommended_for_onboarding).length,
    [availableRecipes],
  );

  const targetProjectName = useMemo(
    () => projects.find((p) => p.slug === targetProjectSlug)?.name ?? targetProjectSlug ?? '',
    [projects, targetProjectSlug],
  );

  const closeCreator = useCallback(() => {
    setAddingCustom(false);
    setCreatorTab('manual');
    setFormError(null);
  }, []);

  const handleAskAgent = useCallback(
    async (agent: AgentPresence, userPrompt: string) => {
      const requestSlug = (targetProjectSlug ?? '').trim();
      if (!isAdmin) throw new Error('Only admins can create autopilot rules.');
      if (!requestSlug) throw new Error('Select a project first.');
      const body = buildAutopilotAgentPrompt({
        agentId: agent.agent_id,
        projectSlug: requestSlug,
        projectName: targetProjectName,
        userPrompt,
      });
      await api.postMessage({
        project_slug: requestSlug,
        channel: AGENT_PROMPT_CHANNEL,
        body,
        mentions: [agent.agent_id],
      });
      showToast(`Asked @${agent.agent_id} in #${AGENT_PROMPT_CHANNEL} to create the autopilot rule`, 'success');
      closeCreator();
    },
    [api, closeCreator, isAdmin, showToast, targetProjectName, targetProjectSlug],
  );

  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    try {
      const [, catalog] = await Promise.all([
        loadAutopilots(targetProjectSlug),
        targetProjectSlug ? loadAutopilotRecipes(targetProjectSlug) : Promise.resolve(null),
      ]);
      if (catalog && catalog.recipes.length > 0) {
        setCatalogRecipes(catalog.recipes);
        setDetectedToolchains(catalog.toolchains);
      }
    } finally {
      setRefreshing(false);
    }
  }, [targetProjectSlug, loadAutopilots, loadAutopilotRecipes]);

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

  const handleOnboardRecommended = async () => {
    if (!isAdmin || busyId || !targetProjectSlug) return;
    setBusyId('__onboard__');
    try {
      await onboardAutopilots({ project_slug: targetProjectSlug });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to onboard language autopilots', 'danger');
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
    const resolvedAction = resolveActionForTrigger(trigger, action);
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
    const isMaintenanceOrHealth =
      resolvedAction === 'health_check' ||
      resolvedAction === 'cleanup_worktrees' ||
      resolvedAction === 'cleanup_caches';
    const resolvedChannel =
      resolvedAction === 'auto_merge'
        ? 'merges'
        : resolvedAction === 'run_verify'
          ? 'reviews'
          : channel.trim().replace(/^#+/, '').toLowerCase() ||
            (isMaintenanceOrHealth ? 'general' : 'reviews');
    const resolvedPrompt =
      resolvedAction === 'post_wakeup'
        ? promptTemplate.trim()
        : resolvedAction === 'cleanup_caches' && cacheToolchain !== 'all'
          ? `toolchain=${cacheToolchain}`
          : '';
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
        channel: resolvedChannel,
        prompt_template: resolvedPrompt,
        cooldown_secs: cd,
      });
      setName('');
      setDescription('');
      setPromptTemplate('');
      setCacheToolchain('all');
      closeCreator();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : 'Failed to create autopilot rule');
    } finally {
      setSavingCustom(false);
    }
  };

  const allowedActions = allowedActionsForTrigger(trigger);
  const effectiveAction = resolveActionForTrigger(trigger, action);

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
      {/* Migration Banner -> New Flows Tab */}
      <Pressable
        accessibilityRole="button"
        onPress={() => router.replace('/flows' as never)}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          padding: spacing.md,
          borderRadius: radius.lg,
          borderCurve: 'continuous',
          backgroundColor: colors.accentSoft,
          borderWidth: 1,
          borderColor: colors.accentBorder,
          opacity: pressed ? 0.8 : 1,
        })}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
          <Icon name="flows" size={18} color={colors.accent} />
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
              Autopilots are now Built-in Flows
            </Text>
            <Text style={[typography.caption, { color: colors.textSecondary }]}>
              Open the Flows tab for visual workflows, Dry Run, Replay Stepper, and Built-ins.
            </Text>
          </View>
        </View>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>Open Flows</Text>
          <Icon name="chevron-right" size={14} color={colors.accent} />
        </View>
      </Pressable>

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
                setCreatorTab('manual');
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
          Deterministic event-driven and scheduled workflows executed by the Hub — verification suites, worktree & language cache hygiene, health audits, wakeups, and policy-gated auto-merge.
        </Text>

        {detectedToolchains.length > 0 ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.xs }}>
            <Text style={[typography.caption, { color: colors.textMuted }]}>Detected languages:</Text>
            {detectedToolchains.map((tc) => (
              <Badge key={tc} label={TOOLCHAIN_LABELS[tc] ?? tc} tone="neutral" />
            ))}
          </View>
        ) : null}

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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
            <Text style={[typography.sectionTitle, { color: colors.accent, flex: 1 }]}>
              CREATE AUTOPILOT RULE
            </Text>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close autopilot builder"
              disabled={savingCustom}
              onPress={closeCreator}
              hitSlop={8}
              style={({ pressed }) => ({ opacity: savingCustom ? 0.5 : pressed ? 0.7 : 1 })}
            >
              <Icon name="close" size={18} color={colors.textMuted} />
            </Pressable>
          </View>

          <CreatorTabSwitcher
            tabs={CREATOR_TABS}
            activeKey={creatorTab}
            onSelect={(key) => {
              setFormError(null);
              setCreatorTab(key);
            }}
            disabled={savingCustom}
          />

          {creatorTab === 'agent' ? (
            <AgentPromptCreator
              projectSlug={targetProjectSlug ?? ''}
              title="Create with an Agent"
              description={`Describe the automation and the agent will configure a valid trigger, action, and guardrails for ${targetProjectName || 'this project'}.`}
              toolName={AUTOPILOT_MCP_TOOLS.create}
              presets={AUTOPILOT_PROMPT_PRESETS}
              placeholder="e.g. every morning, wake the opposite reviewer on PRs that have been green for over a day…"
              actionLabel="Create Autopilot"
              resetKey={targetProjectSlug ?? ''}
              onCancel={closeCreator}
              onSubmit={handleAskAgent}
            />
          ) : (
            <>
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
                        setAction(defaultActionForTrigger(opt.value));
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

            {allowedActions.length > 1 ? (
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>Action</Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {allowedActions.map((opt) => {
                    const active = effectiveAction === opt;
                    return (
                      <Pressable
                        key={opt}
                        onPress={() => setAction(opt)}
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
                          {ACTION_PICKER_LABELS[opt]}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
              </View>
            ) : null}

            {trigger === 'schedule' ? (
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
                {effectiveAction === 'health_check' ||
                effectiveAction === 'cleanup_worktrees' ||
                effectiveAction === 'cleanup_caches' ? (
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
            ) : null}

            {effectiveAction === 'cleanup_caches' ? (
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Language Cache Scope
                </Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {(['all', ...ALL_TOOLCHAINS] as const).map((tc) => {
                    const active = cacheToolchain === tc;
                    return (
                      <Pressable
                        key={tc}
                        onPress={() => setCacheToolchain(tc)}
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
                          {tc === 'all' ? 'All detected' : TOOLCHAIN_LABELS[tc]}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
              </View>
            ) : null}

            {effectiveAction === 'auto_merge' ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'flex-start',
                  gap: spacing.xs,
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 8,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                }}
              >
                <View style={{ paddingTop: 2 }}>
                  <Icon name="shield" size={14} color={colors.accent} />
                </View>
                <Text
                  style={[
                    typography.caption,
                    { color: colors.textSecondary, lineHeight: 17, flex: 1 },
                  ]}
                >
                  Hub-executed auto-merge enforces the exact same cross-model approval, live green CI, conflict-free, goal, delegation, and global pause gates as bridge_pr_merge.
                </Text>
              </View>
            ) : null}

            {effectiveAction === 'post_wakeup' ? (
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
                    Message Template (optional; supports {'{pr} {title} {sha} {suite} {agent} {project} {details}'})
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
                onPress={closeCreator}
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
            </>
          )}
        </View>
      ) : null}

      {/* Admin 1-Tap Quick-Add Recipes */}
      {isAdmin && availableRecipes.length > 0 ? (
        <View style={{ gap: spacing.sm }}>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs,
            }}
          >
            <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
              ONE-TAP RECIPES
            </Text>
            {pendingOnboardingCount > 0 ? (
              <Pressable
                accessibilityRole="button"
                disabled={Boolean(busyId)}
                onPress={() => void handleOnboardRecommended()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 28,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.full,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: busyId === '__onboard__' ? 0.55 : pressed ? 0.8 : 1,
                })}
              >
                <Icon name="sparkles" size={12} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  {busyId === '__onboard__'
                    ? 'Onboarding…'
                    : `Onboard ${pendingOnboardingCount} Recommended`}
                </Text>
              </Pressable>
            ) : null}
          </View>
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
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    <Badge label={recipe.badge} tone="accent" />
                    {recipe.toolchain ? (
                      <Badge
                        label={TOOLCHAIN_LABELS[recipe.toolchain] ?? recipe.toolchain}
                        tone="neutral"
                      />
                    ) : recipe.recommended_for_onboarding ? (
                      <Badge label="Recommended" tone="success" />
                    ) : null}
                  </View>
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
            const actionBadge = actionBadgeMeta(rule.action);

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
                    <BridgeSwitch
                      value={rule.enabled}
                      disabled={busy}
                      onValueChange={() => void handleToggleEnabled(rule)}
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
                    tone={actionBadge.tone}
                    icon={actionBadge.icon}
                  />
                  {rule.action === 'post_wakeup' && rule.target_agent ? (
                    <Badge label={`@${rule.target_agent}`} tone="neutral" mono />
                  ) : null}
                  {rule.action === 'cleanup_caches' ? (
                    <Badge
                      label={(() => {
                        const tc = parseCacheToolchainFilter(rule.prompt_template);
                        return tc ? (TOOLCHAIN_LABELS[tc] ?? tc) : 'All detected languages';
                      })()}
                      tone="neutral"
                    />
                  ) : null}
                  {rule.action === 'post_wakeup' ||
                  rule.action === 'health_check' ||
                  rule.action === 'cleanup_worktrees' ||
                  rule.action === 'cleanup_caches' ? (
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
    <BridgeRefreshScrollView
      contentInsetAdjustmentBehavior="automatic"
      refreshing={refreshing}
      onRefresh={() => handleRefresh()}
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
    </BridgeRefreshScrollView>
  );
}
