import * as Haptics from 'expo-haptics';
import { useFocusEffect, useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { ActiveRunPill } from '@/components/active-run-pill';
import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { GoalMeetingEditorModal } from '@/components/goal-meeting-editor-modal';
import { GoalProofGallery } from '@/components/goal-proof-gallery';
import { GoalSettingsModal } from '@/components/goal-settings-modal';
import { GoalsTrendChart } from '@/components/goals-trend-chart';
import { Icon, type IconName } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { isGoalDraftSessionThread } from '@/lib/agent-prompt-creators';
import { ApiError } from '@/lib/api';
import { formatRelativeTime, formatStatusLabel } from '@/lib/format';
import {
  collectGoalProofItems,
  computeGoalChecklistProgress,
  computeGoalWorkSummary,
  countOpenBlockers,
  defaultCrewStrategySyncConfig,
  describeGoalMissionState,
  formatExperimentDelta,
  formatGoalHeadlineValue,
  formatGoalProgressNote,
  formatGoalTargetText,
  formatMeetingSchedule,
  formatMetricValue,
  GOAL_STEP_SIGNOFF_APPROVE_DECISION,
  GOAL_STEP_SIGNOFF_DEFER_DECISION,
  GOAL_STEP_SIGNOFF_ITERATE_DECISION,
  goalAutonomyLevelLabel,
  goalAutonomyLevelTone,
  goalCadenceLabel,
  goalCrewRoleLabel,
  goalEvidenceSourceLabel,
  goalExperimentStatusLabel,
  goalExperimentStatusTone,
  goalMeetingStatusLabel,
  goalMeetingStatusTone,
  goalStatusLabel,
  goalStatusTone,
  groupGoalWorkByMilestone,
  isGoalMeetingActive,
  isWorkItemDone,
  MAX_GOAL_STEERING_FOCUS_CHARS,
  normalizeGoalAutonomy,
  resolveGoalRunTargetLabel,
  resolveGoalTurnBurn,
  shortSha,
} from '@/lib/goals';
import { resolveGoalProjectSync } from '@/lib/project-switch';
import { useBridgeStore } from '@/state/bridge-store';
import {
  DESKTOP_BREAKPOINT,
  MIN_TOUCH_TARGET,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';
import type {
  Goal,
  GoalCheckin,
  GoalEvidence,
  GoalEvidenceSource,
  GoalExperiment,
  GoalExperimentStatus,
  GoalLink,
  GoalLinkKind,
  GoalMeeting,
  GoalMeetingConfig,
  GoalStatus,
  GoalStepSubmission,
  ItemStatus,
  Milestone,
  UpdateGoalAutonomyInput,
  UpdateGoalInput,
  UpsertGoalMeetingConfigInput,
  WorkItem,
} from '@/types/bridge';

export type GoalDetailTab = 'overview' | 'work' | 'meetings' | 'experiments';

type EvidenceFilter = 'all' | GoalEvidenceSource;
type ExperimentFilter = 'all' | GoalExperimentStatus;

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function itemStatusTone(status: ItemStatus): BadgeTone {
  switch (status) {
    case 'approved':
    case 'merged':
      return 'success';
    case 'changes_requested':
    case 'blocked':
      return 'danger';
    case 'in_review':
    case 'in_progress':
      return 'warning';
    case 'ready':
      return 'accent';
    default:
      return 'neutral';
  }
}

function priorityTone(priority: WorkItem['priority']): BadgeTone {
  if (priority === 'P0') return 'danger';
  if (priority === 'P1') return 'warning';
  return 'muted';
}

function RecapListBlock({
  title,
  items,
  tone = 'neutral',
}: {
  title: string;
  items: readonly string[];
  tone?: 'neutral' | 'warning' | 'accent';
}) {
  const { colors } = useAppTheme();
  if (items.length === 0) return null;
  const bg =
    tone === 'warning'
      ? colors.warningSoft
      : tone === 'accent'
        ? colors.accentSoft
        : colors.surfaceMuted;
  const border =
    tone === 'warning'
      ? colors.warningBorder
      : tone === 'accent'
        ? colors.accentBorder
        : colors.borderSubtle;
  const headingColor =
    tone === 'warning'
      ? colors.warning
      : tone === 'accent'
        ? colors.accent
        : colors.textMuted;

  return (
    <View
      style={{
        padding: spacing.sm,
        borderRadius: radius.sm,
        backgroundColor: bg,
        borderWidth: 1,
        borderColor: border,
        gap: 4,
      }}
    >
      <Text style={[typography.caption, { color: headingColor, fontWeight: '700', fontSize: 11 }]}>
        {title}
      </Text>
      {items.map((entry, idx) => (
        <Text key={`${title}-${idx}`} style={[typography.caption, { color: colors.textSecondary }]}>
          {`• ${entry}`}
        </Text>
      ))}
    </View>
  );
}

interface GoalActionMenuRowProps {
  icon: IconName;
  label: string;
  subtitle?: string;
  accessibilityLabel?: string;
  tone?: 'default' | 'accent' | 'warning';
  busy?: boolean;
  disabled?: boolean;
  onPress: () => void;
}

function GoalActionMenuRow({
  icon,
  label,
  subtitle,
  accessibilityLabel,
  tone = 'default',
  busy = false,
  disabled = false,
  onPress,
}: GoalActionMenuRowProps) {
  const { colors } = useAppTheme();
  const iconColor =
    tone === 'warning'
      ? colors.warning
      : tone === 'accent'
        ? colors.accent
        : colors.textSecondary;
  const iconBg =
    tone === 'warning'
      ? colors.warningSoft
      : tone === 'accent'
        ? colors.accentSoft
        : colors.surfaceMuted;
  const labelColor =
    tone === 'warning'
      ? colors.warning
      : tone === 'accent'
        ? colors.accent
        : colors.text;

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel ?? label}
      accessibilityState={{ disabled: disabled || busy, busy }}
      disabled={disabled || busy}
      onPress={onPress}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: 10,
        minHeight: MIN_TOUCH_TARGET,
        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
        opacity: disabled || busy ? 0.5 : 1,
      })}
    >
      <View
        style={{
          width: 28,
          height: 28,
          borderRadius: radius.sm,
          borderCurve: 'continuous',
          backgroundColor: iconBg,
          alignItems: 'center',
          justifyContent: 'center',
        }}
      >
        {busy ? (
          <BridgeLoader size="xs" color={iconColor} accessibilityLabel={label} />
        ) : (
          <Icon name={icon} size={15} color={iconColor} />
        )}
      </View>
      <View style={{ flex: 1, minWidth: 0 }}>
        <Text numberOfLines={1} style={[typography.subhead, { color: labelColor, fontWeight: '600' }]}>
          {label}
        </Text>
        {subtitle ? (
          <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
            {subtitle}
          </Text>
        ) : null}
      </View>
    </Pressable>
  );
}

export function GoalDetailScreen({
  goalId,
  initialTab = 'overview',
}: {
  goalId: string;
  initialTab?: GoalDetailTab;
}) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { width, height } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const {
    api,
    agents,
    activeProjectSlug,
    activeRuns,
    approvals,
    caller,
    items,
    milestones,
    threads,
    projectDispatchSettings,
    goalsRevision,
    selectProject,
    decideApproval,
    openRunInspector,
    showToast,
  } = useBridgeStore();

  const isAdmin = caller?.role === 'admin';
  const canWrite = caller?.role !== 'read_only';

  const agentById = useMemo(() => {
    const map = new Map<string, (typeof agents)[number]>();
    for (const a of agents) map.set(a.agent_id.toLowerCase(), a);
    return map;
  }, [agents]);
  const agentLabelById = useMemo(() => {
    const map = new Map<string, string>();
    for (const a of agents) map.set(a.agent_id.toLowerCase(), a.display_name || a.agent_id);
    return map;
  }, [agents]);

  const [activeTab, setActiveTab] = useState<GoalDetailTab>(initialTab);
  const [goal, setGoal] = useState<Goal | null>(null);
  const [evidence, setEvidence] = useState<GoalEvidence[]>([]);
  const [timelineEvidence, setTimelineEvidence] = useState<GoalEvidence[] | null>(null);
  const [timelineLoading, setTimelineLoading] = useState(false);
  const [evidenceFilter, setEvidenceFilter] = useState<EvidenceFilter>('all');
  const [checkins, setCheckins] = useState<GoalCheckin[]>([]);
  const [meetingConfigs, setMeetingConfigs] = useState<GoalMeetingConfig[]>([]);
  const [meetings, setMeetings] = useState<GoalMeeting[]>([]);
  const [stepSubmissions, setStepSubmissions] = useState<GoalStepSubmission[]>([]);
  const [experiments, setExperiments] = useState<GoalExperiment[]>([]);
  const [experimentFilter, setExperimentFilter] = useState<ExperimentFilter>('all');

  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [mutating, setMutating] = useState(false);
  const [runningCheckin, setRunningCheckin] = useState(false);
  const [triggeringPlan, setTriggeringPlan] = useState(false);
  const [startingMeetingId, setStartingMeetingId] = useState<string | null>(null);
  const [cancellingMeetingId, setCancellingMeetingId] = useState<string | null>(null);
  const [decidingSubmissionId, setDecidingSubmissionId] = useState<string | null>(null);
  const [iteratingSubmissionId, setIteratingSubmissionId] = useState<string | null>(null);
  const [iterationFeedback, setIterationFeedback] = useState('');

  const [confirmPause, setConfirmPause] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [actionsMenuOpen, setActionsMenuOpen] = useState(false);
  const [actionsMenuTop, setActionsMenuTop] = useState<number | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [meetingEditorOpen, setMeetingEditorOpen] = useState(false);
  const [editingMeetingConfig, setEditingMeetingConfig] = useState<GoalMeetingConfig | null>(null);

  const [linkPickerOpen, setLinkPickerOpen] = useState(false);
  const [linkKind, setLinkKind] = useState<GoalLinkKind>('item');
  const [linkChecklistStepId, setLinkChecklistStepId] = useState<string | null>(null);

  const [newExpOpen, setNewExpOpen] = useState(false);
  const [newExpTitle, setNewExpTitle] = useState('');
  const [newExpHypothesis, setNewExpHypothesis] = useState('');
  const [newExpStatus, setNewExpStatus] = useState<GoalExperimentStatus>('proposed');
  const [newExpNotes, setNewExpNotes] = useState('');

  const [editingSteeringFocus, setEditingSteeringFocus] = useState(false);
  const [steeringFocusDraft, setSteeringFocusDraft] = useState('');
  const [savingSteeringFocus, setSavingSteeringFocus] = useState(false);
  const [togglingNeedsHumanId, setTogglingNeedsHumanId] = useState<string | null>(null);
  const [itemOverrides, setItemOverrides] = useState<Record<string, WorkItem>>({});

  const detailReqRef = useRef(0);
  const evidenceReqRef = useRef(0);
  const activeGoalIdRef = useRef(goalId);
  const activeEvidenceFilterRef = useRef<EvidenceFilter>(evidenceFilter);
  const actionsButtonRef = useRef<React.ComponentRef<typeof View>>(null);

  useEffect(() => {
    setActiveTab(initialTab);
  }, [goalId, initialTab]);

  useEffect(() => {
    activeEvidenceFilterRef.current = evidenceFilter;
  }, [evidenceFilter]);

  const fetchDetail = useCallback(
    async (opts?: { isRefresh?: boolean }) => {
      if (!goalId) {
        setLoadError('Missing goal identifier.');
        setLoading(false);
        return;
      }
      const reqId = ++detailReqRef.current;
      const reqFilter = activeEvidenceFilterRef.current;
      if (!opts?.isRefresh) setLoading(true);
      setLoadError(null);
      try {
        const [
          loadedGoal,
          loadedEv,
          loadedFilteredEv,
          loadedCheckins,
          loadedConfigs,
          loadedMeetings,
          loadedSubmissions,
          loadedExperiments,
        ] = await Promise.all([
          api.getGoal(goalId),
          api.listGoalEvidence(goalId, { limit: 150 }),
          reqFilter === 'all'
            ? Promise.resolve<GoalEvidence[] | null>(null)
            : api.listGoalEvidence(goalId, { source: reqFilter, limit: 150 }),
          api.listGoalCheckins(goalId, 10).catch(() => [] as GoalCheckin[]),
          api.listGoalMeetingConfigs(goalId).catch(() => [] as GoalMeetingConfig[]),
          api.listGoalMeetings(goalId).catch(() => [] as GoalMeeting[]),
          api.listGoalStepSubmissions(goalId).catch(() => [] as GoalStepSubmission[]),
          api.listGoalExperiments(goalId).catch(() => [] as GoalExperiment[]),
        ]);
        if (reqId !== detailReqRef.current || activeGoalIdRef.current !== goalId) return;
        setGoal(loadedGoal);
        setEvidence(loadedEv);
        if (loadedFilteredEv !== null && activeEvidenceFilterRef.current === reqFilter) {
          setTimelineEvidence(loadedFilteredEv);
        }
        setCheckins(loadedCheckins);
        setMeetingConfigs(loadedConfigs);
        setMeetings(loadedMeetings);
        setStepSubmissions(loadedSubmissions);
        setExperiments(loadedExperiments);
      } catch (err) {
        if (reqId !== detailReqRef.current || activeGoalIdRef.current !== goalId) return;
        const msg =
          err instanceof ApiError && err.status === 404
            ? 'Goal not found or already deleted.'
            : err instanceof Error
              ? err.message
              : 'Failed to load goal details';
        setLoadError(msg);
      } finally {
        if (reqId === detailReqRef.current) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [api, goalId],
  );

  const fetchFilteredEvidence = useCallback(
    async (filter: EvidenceFilter) => {
      const reqId = ++evidenceReqRef.current;
      if (filter === 'all') {
        setTimelineEvidence(null);
        setTimelineLoading(false);
        return;
      }
      setTimelineEvidence(null);
      setTimelineLoading(true);
      try {
        const filtered = await api.listGoalEvidence(goalId, { source: filter, limit: 150 });
        if (
          reqId !== evidenceReqRef.current ||
          activeGoalIdRef.current !== goalId ||
          activeEvidenceFilterRef.current !== filter
        ) {
          return;
        }
        setTimelineEvidence(filtered);
      } catch (err) {
        if (reqId === evidenceReqRef.current && activeGoalIdRef.current === goalId) {
          showToast(err instanceof Error ? err.message : 'Failed to filter evidence', 'danger');
        }
      } finally {
        if (reqId === evidenceReqRef.current) {
          setTimelineLoading(false);
        }
      }
    },
    [api, goalId, showToast],
  );

  useEffect(() => {
    activeGoalIdRef.current = goalId;
    detailReqRef.current += 1;
    evidenceReqRef.current += 1;
    setGoal(null);
    setEvidence([]);
    setTimelineEvidence(null);
    setEvidenceFilter('all');
    activeEvidenceFilterRef.current = 'all';
    setExperimentFilter('all');
    setCheckins([]);
    setMeetingConfigs([]);
    setMeetings([]);
    setStepSubmissions([]);
    setExperiments([]);
    setConfirmPause(false);
    setConfirmDelete(false);
    setActionsMenuOpen(false);
    setSettingsOpen(false);
    setMeetingEditorOpen(false);
    setLinkPickerOpen(false);
    setEditingSteeringFocus(false);
    setSteeringFocusDraft('');
    setItemOverrides({});
    void fetchDetail();
  }, [fetchDetail, goalId]);

  // Refresh live when goals update over SSE.
  const lastSeenGoalsRevisionRef = useRef(goalsRevision);
  useEffect(() => {
    if (goalsRevision === lastSeenGoalsRevisionRef.current) return;
    lastSeenGoalsRevisionRef.current = goalsRevision;
    void fetchDetail({ isRefresh: true });
  }, [fetchDetail, goalsRevision]);

  // Refresh if an approval tied to a pending step submission changes state.
  const approvalFingerprint = useMemo(() => {
    const ids = new Set(
      stepSubmissions.map((s) => s.approval_id).filter((id): id is string => Boolean(id)),
    );
    if (ids.size === 0) return '';
    return approvals
      .filter((a) => ids.has(a.id))
      .map((a) => `${a.id}:${a.state}`)
      .sort()
      .join('|');
  }, [approvals, stepSubmissions]);
  const prevApprovalFingerprintRef = useRef(approvalFingerprint);
  useEffect(() => {
    if (approvalFingerprint === prevApprovalFingerprintRef.current) return;
    prevApprovalFingerprintRef.current = approvalFingerprint;
    if (approvalFingerprint) {
      void fetchDetail({ isRefresh: true });
    }
  }, [approvalFingerprint, fetchDetail]);

  // Refresh silently when returning from a thread or task detail screen.
  const hasFocusedOnceRef = useRef(false);
  useFocusEffect(
    useCallback(() => {
      if (!hasFocusedOnceRef.current) {
        hasFocusedOnceRef.current = true;
        return;
      }
      void fetchDetail({ isRefresh: true });
    }, [fetchDetail]),
  );

  const activeMeeting = useMemo(
    () => meetings.find((m) => isGoalMeetingActive(m)) ?? null,
    [meetings],
  );

  // Light 6s refresh ONLY while a live meeting is actively in progress.
  useEffect(() => {
    if (!activeMeeting) return undefined;
    const timer = setInterval(() => {
      void fetchDetail({ isRefresh: true });
    }, 6000);
    return () => clearInterval(timer);
  }, [activeMeeting, fetchDetail]);

  useEffect(() => {
    if (goal?.status && goal.status !== 'active') setConfirmPause(false);
  }, [goal?.status]);

  const activeProjectSlugRef = useRef(activeProjectSlug);
  activeProjectSlugRef.current = activeProjectSlug;
  const hasActiveProject = Boolean(activeProjectSlug);
  const syncedGoalProjectKeyRef = useRef<string | null>(null);

  useEffect(() => {
    const { nextSyncedKey, targetProjectSlug } = resolveGoalProjectSync({
      lastSyncedKey: syncedGoalProjectKeyRef.current,
      goalId: goal?.id,
      goalProjectSlug: goal?.project_slug,
      currentProjectSlug: activeProjectSlugRef.current,
    });
    syncedGoalProjectKeyRef.current = nextSyncedKey;
    if (targetProjectSlug) {
      void selectProject(targetProjectSlug);
    }
  }, [goal?.id, goal?.project_slug, hasActiveProject, selectProject]);

  const handleBack = useCallback(() => {
    if (Platform.OS === 'web') {
      router.replace('/board?tab=goals' as never);
    } else {
      router.navigate('/board?tab=goals' as never);
    }
  }, [router]);

  const handleRefresh = useCallback(() => {
    setRefreshing(true);
    void fetchDetail({ isRefresh: true });
  }, [fetchDetail]);

  const closeActionsMenu = useCallback(() => {
    setActionsMenuOpen(false);
    setConfirmPause(false);
  }, []);

  const handleOpenActionsMenu = useCallback(() => {
    selectionHaptic();
    setConfirmPause(false);
    const fallbackTop = insets.top + spacing.sm + 36 + 8;
    const trigger = actionsButtonRef.current;
    if (trigger && typeof trigger.measureInWindow === 'function') {
      trigger.measureInWindow((_x, y, _w, h) => {
        if (Number.isFinite(y) && Number.isFinite(h) && h > 0) {
          setActionsMenuTop(Math.max(spacing.sm, Math.round(y + h + 6)));
        } else {
          setActionsMenuTop(fallbackTop);
        }
        setActionsMenuOpen(true);
      });
    } else {
      setActionsMenuTop(fallbackTop);
      setActionsMenuOpen(true);
    }
  }, [insets.top]);

  const projectSlug = goal?.project_slug ?? '';
  const projectMilestones = useMemo(
    () => milestones.filter((m) => !projectSlug || m.project_slug === projectSlug),
    [milestones, projectSlug],
  );
  const projectItems = useMemo(
    () =>
      items
        .filter((i) => !projectSlug || i.project_slug === projectSlug)
        .map((item) => {
          const override = itemOverrides[item.id];
          if (!override) return item;
          if ((item.updated_at || '') > (override.updated_at || '')) return item;
          return override;
        }),
    [itemOverrides, items, projectSlug],
  );
  const itemsById = useMemo(() => {
    const map = new Map<string, WorkItem>();
    for (const item of projectItems) map.set(item.id, item);
    return map;
  }, [projectItems]);
  const projectThreads = useMemo(
    () => threads.filter((t) => !projectSlug || t.project_slug === projectSlug),
    [threads, projectSlug],
  );
  const linkableProjectThreads = useMemo(
    () => projectThreads.filter((t) => !t.archived_at && !isGoalDraftSessionThread(t)),
    [projectThreads],
  );
  const milestoneById = useMemo(() => {
    const map = new Map<string, Milestone>();
    for (const m of projectMilestones) map.set(m.id, m);
    return map;
  }, [projectMilestones]);

  const projectSettings = useMemo(
    () =>
      projectDispatchSettings.find(
        (p) => p.project_slug.toLowerCase() === projectSlug.toLowerCase(),
      ),
    [projectDispatchSettings, projectSlug],
  );
  const projectAgentEdits =
    projectSettings?.max_permission_profile !== 'read_review_reply' &&
    (projectSettings?.local
      ? projectSettings.local.allow_agent_worktree_edit &&
        (projectSettings.allow_agent_worktree_edit ?? true)
      : projectSettings?.allow_agent_worktree_edit ?? false);

  const normalizedAutonomy = useMemo(
    () => normalizeGoalAutonomy(goal?.autonomy),
    [goal?.autonomy],
  );

  const workSummary = useMemo(
    () =>
      goal
        ? computeGoalWorkSummary(goal, projectItems, projectMilestones, activeRuns, meetings)
        : null,
    [activeRuns, goal, meetings, projectItems, projectMilestones],
  );

  const pendingSubmissions = useMemo(
    () => stepSubmissions.filter((s) => s.status === 'pending_review'),
    [stepSubmissions],
  );
  const pendingSubmissionsByStepId = useMemo(() => {
    const map = new Map<string, GoalStepSubmission[]>();
    for (const sub of pendingSubmissions) {
      const list = map.get(sub.checklist_item_id);
      if (list) list.push(sub);
      else map.set(sub.checklist_item_id, [sub]);
    }
    return map;
  }, [pendingSubmissions]);

  const turnBurn = useMemo(
    () => (goal ? resolveGoalTurnBurn(goal, checkins[0]) : null),
    [checkins, goal],
  );
  const turnsUsedToday = turnBurn?.turnsUsedToday ?? 0;

  const checklistProgressByStepId = useMemo(
    () =>
      goal && goal.kind === 'checklist'
        ? computeGoalChecklistProgress(goal, projectItems)
        : {},
    [goal, projectItems],
  );

  const milestoneGroups = useMemo(
    () =>
      workSummary
        ? groupGoalWorkByMilestone(workSummary.allItems, workSummary.linkedMilestones)
        : [],
    [workSummary],
  );

  const proofItems = useMemo(
    () => collectGoalProofItems(evidence, experiments, stepSubmissions, goal?.metric_unit),
    [evidence, experiments, goal?.metric_unit, stepSubmissions],
  );

  const missionState = useMemo(() => {
    if (!goal || !workSummary) return null;
    return describeGoalMissionState({
      goal,
      activeWork: workSummary,
      activeMeeting,
      pendingSubmissionsCount: pendingSubmissions.length,
    });
  }, [activeMeeting, goal, pendingSubmissions.length, workSummary]);

  const enabledMeetingsCount = useMemo(
    () => meetingConfigs.filter((c) => c.enabled).length,
    [meetingConfigs],
  );
  const pastMeetings = useMemo(
    () => meetings.filter((m) => !isGoalMeetingActive(m)),
    [meetings],
  );
  const filteredExperiments = useMemo(() => {
    if (experimentFilter === 'all') return experiments;
    return experiments.filter((e) => e.status === experimentFilter);
  }, [experimentFilter, experiments]);
  const displayedEvidence = evidenceFilter === 'all' ? evidence : (timelineEvidence ?? []);

  // --- Mutations ---
  const handleStatusChange = async (nextStatus: GoalStatus) => {
    if (!goal || mutating) return;
    setMutating(true);
    try {
      const updated = await api.updateGoal(goal.id, { status: nextStatus });
      setGoal(updated);
      setConfirmPause(false);
      showToast(
        goal.status === 'draft' && nextStatus === 'active'
          ? 'Goal activated — kicking off autonomous loop'
          : `Goal marked ${goalStatusLabel(nextStatus)}`,
        'success',
      );
      void fetchDetail({ isRefresh: true });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Status update failed', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleSaveGoalSettings = async (patch: UpdateGoalInput) => {
    if (!goal || mutating) return;
    setMutating(true);
    try {
      const updated = await api.updateGoal(goal.id, patch);
      setGoal(updated);
      setSettingsOpen(false);
      showToast('Goal settings saved', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Settings update failed', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleSaveSteeringFocus = async () => {
    if (!goal || !isAdmin || savingSteeringFocus) return;
    const trimmed = steeringFocusDraft.trim();
    if (!trimmed) return;
    setSavingSteeringFocus(true);
    try {
      const updated = await api.updateGoal(goal.id, {
        steering_focus: trimmed.slice(0, MAX_GOAL_STEERING_FOCUS_CHARS),
      });
      setGoal(updated);
      setEditingSteeringFocus(false);
      showToast('Steering focus saved', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to save steering focus', 'danger');
    } finally {
      setSavingSteeringFocus(false);
    }
  };

  const handleClearSteeringFocus = async () => {
    if (!goal || !isAdmin || savingSteeringFocus) return;
    setSavingSteeringFocus(true);
    try {
      const updated = await api.updateGoal(goal.id, { clear_steering_focus: true });
      setGoal(updated);
      setSteeringFocusDraft('');
      setEditingSteeringFocus(false);
      showToast('Steering focus cleared', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to clear steering focus', 'danger');
    } finally {
      setSavingSteeringFocus(false);
    }
  };

  const handleToggleNeedsHuman = async (item: WorkItem) => {
    if (!canWrite || togglingNeedsHumanId) return;
    const nextNeedsHuman = !Boolean(item.needs_human);
    setTogglingNeedsHumanId(item.id);
    try {
      const updated = await api.updateItem(item.id, { needs_human: nextNeedsHuman });
      setItemOverrides((prev) => ({ ...prev, [updated.id]: updated }));
      showToast(
        nextNeedsHuman
          ? 'Marked Needs Human — moved to Your Turn'
          : 'Returned task to agent Auto-Drive',
        'success',
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update task handoff', 'danger');
    } finally {
      setTogglingNeedsHumanId(null);
    }
  };

  const handleAutonomyChange = async (patch: UpdateGoalAutonomyInput) => {
    if (!goal || mutating) return;
    setMutating(true);
    try {
      const updated = await api.setGoalAutonomy(goal.id, patch);
      setGoal(updated);
      showToast('Goal autonomy updated', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update autonomy', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleRunCheckin = async () => {
    if (!goal || !isAdmin || runningCheckin || mutating) return;
    setRunningCheckin(true);
    try {
      const res = await api.runGoalCheckin(goal.id);
      setGoal(res.goal);
      void fetchDetail({ isRefresh: true });
      showToast(
        res.checkin.status === 'awaiting_measurement'
          ? `Started check-in round #${res.checkin.round_number}`
          : `Check-in round #${res.checkin.round_number} posted`,
        'success',
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to run check-in', 'danger');
    } finally {
      setRunningCheckin(false);
    }
  };

  const handleTriggerPlan = async () => {
    if (!goal || !isAdmin || triggeringPlan || mutating) return;
    setTriggeringPlan(true);
    try {
      const res = await api.triggerGoalPlan(goal.id);
      void fetchDetail({ isRefresh: true });
      showToast(
        res.meeting_id
          ? 'Launched planning meeting for next wave'
          : res.triggered
            ? 'Triggered lead planning wave'
            : 'Planning wave already in progress',
        'success',
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to trigger planning wave', 'danger');
    } finally {
      setTriggeringPlan(false);
    }
  };

  const handleStartMeeting = async (configId?: string) => {
    if (!goal || !isAdmin || startingMeetingId || activeMeeting) return;
    const key = configId ?? '__adhoc__';
    setStartingMeetingId(key);
    try {
      const started = await api.startGoalMeeting(
        goal.id,
        configId
          ? { config_id: configId }
          : {
              title: 'Crew Strategy Sync',
              participants: normalizedAutonomy.crew,
              discussion_rounds: 2,
              max_turns: 8,
              allow_actions: normalizedAutonomy.autonomy_level !== 'advise',
              post_mode: 'linked_thread_with_recap',
            },
      );
      setMeetings((prev) => [started, ...prev.filter((m) => m.id !== started.id)]);
      setActiveTab('meetings');
      showToast(`Started meeting "${started.title}"`, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to start meeting', 'danger');
    } finally {
      setStartingMeetingId(null);
    }
  };

  const handleCancelMeeting = async (meetingId: string) => {
    if (!goal || !isAdmin || cancellingMeetingId) return;
    setCancellingMeetingId(meetingId);
    try {
      const updated = await api.cancelGoalMeeting(goal.id, meetingId);
      setMeetings((prev) => prev.map((m) => (m.id === updated.id ? updated : m)));
      showToast('Meeting cancelled', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to cancel meeting', 'danger');
    } finally {
      setCancellingMeetingId(null);
    }
  };

  const handleSaveMeetingConfig = async (
    payload: UpsertGoalMeetingConfigInput,
    existingId?: string,
  ) => {
    if (!goal || mutating) return;
    setMutating(true);
    try {
      const saved = existingId
        ? await api.updateGoalMeetingConfig(goal.id, existingId, payload)
        : await api.createGoalMeetingConfig(goal.id, payload);
      setMeetingConfigs((prev) =>
        existingId
          ? prev.map((c) => (c.id === saved.id ? saved : c))
          : [saved, ...prev],
      );
      setMeetingEditorOpen(false);
      setEditingMeetingConfig(null);
      showToast(existingId ? 'Meeting schedule updated' : 'Meeting schedule created', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to save meeting', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleToggleMeetingConfig = async (cfg: GoalMeetingConfig) => {
    if (!goal || !isAdmin || mutating) return;
    setMutating(true);
    try {
      const updated = await api.updateGoalMeetingConfig(goal.id, cfg.id, {
        enabled: !cfg.enabled,
      });
      setMeetingConfigs((prev) => prev.map((c) => (c.id === updated.id ? updated : c)));
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to toggle meeting', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleDeleteMeetingConfig = async (configId: string) => {
    if (!goal || !isAdmin || mutating) return;
    setMutating(true);
    try {
      await api.deleteGoalMeetingConfig(goal.id, configId);
      setMeetingConfigs((prev) => prev.filter((c) => c.id !== configId));
      setMeetingEditorOpen(false);
      setEditingMeetingConfig(null);
      showToast('Meeting schedule deleted', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete meeting', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleToggleChecklist = async (itemId: string) => {
    if (!goal || !isAdmin || mutating) return;
    setMutating(true);
    try {
      const fresh = await api.getGoal(goal.id);
      const target = fresh.checklist.find((item) => item.id === itemId);
      if (!target) {
        setGoal(fresh);
        showToast('That checklist step was removed elsewhere. Refreshed goal.', 'info');
        return;
      }
      const nextList = fresh.checklist.map((item) =>
        item.id === itemId ? { ...item, done: !item.done } : item,
      );
      const updated = await api.updateGoal(goal.id, { checklist: nextList });
      setGoal(updated);
      void fetchDetail({ isRefresh: true });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update checklist', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleDecideStepSubmission = async (
    sub: GoalStepSubmission,
    action: 'approve' | 'iterate' | 'defer',
    feedback?: string,
  ) => {
    if (!goal || !isAdmin || decidingSubmissionId) return;
    setDecidingSubmissionId(sub.id);
    try {
      if (sub.approval_id) {
        const decision =
          action === 'approve'
            ? GOAL_STEP_SIGNOFF_APPROVE_DECISION
            : action === 'iterate'
              ? GOAL_STEP_SIGNOFF_ITERATE_DECISION
              : GOAL_STEP_SIGNOFF_DEFER_DECISION;
        await decideApproval(sub.approval_id, {
          decision,
          other_text: action === 'iterate' && feedback?.trim() ? feedback.trim() : undefined,
        });
      } else if (action === 'approve') {
        const nextList = goal.checklist.map((c) =>
          c.id === sub.checklist_item_id ? { ...c, done: true, proof: sub.proof || c.proof } : c,
        );
        await api.updateGoal(goal.id, { checklist: nextList });
      }
      setIteratingSubmissionId(null);
      setIterationFeedback('');
      await fetchDetail({ isRefresh: true });
      showToast(
        action === 'approve'
          ? 'Step verified & checked off'
          : action === 'iterate'
            ? 'Requested iteration from crew'
            : 'Step sign-off deferred',
        action === 'approve' ? 'success' : 'info',
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to record sign-off decision', 'danger');
    } finally {
      setDecidingSubmissionId(null);
    }
  };

  const handleAddLink = async (kind: GoalLinkKind, targetId: string) => {
    if (!goal || mutating) return;
    setMutating(true);
    try {
      await api.addGoalLink(goal.id, {
        target_kind: kind,
        target_id: targetId,
        checklist_item_id: linkChecklistStepId || undefined,
      });
      setLinkPickerOpen(false);
      setLinkChecklistStepId(null);
      await fetchDetail({ isRefresh: true });
      showToast('Link added to goal', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to add link', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleRemoveLink = async (link: GoalLink) => {
    if (!goal || mutating) return;
    setMutating(true);
    try {
      await api.removeGoalLink(goal.id, link.target_kind, link.target_id);
      await fetchDetail({ isRefresh: true });
      showToast('Link removed', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to remove link', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleCreateExperiment = async () => {
    if (!goal || !newExpTitle.trim() || mutating) return;
    setMutating(true);
    try {
      const created = await api.upsertGoalExperiment(goal.id, {
        title: newExpTitle.trim(),
        hypothesis: newExpHypothesis.trim(),
        status: newExpStatus,
        outcome_notes: newExpNotes.trim() || null,
      });
      setExperiments((prev) => [created, ...prev.filter((e) => e.id !== created.id)]);
      setNewExpTitle('');
      setNewExpHypothesis('');
      setNewExpNotes('');
      setNewExpStatus('proposed');
      setNewExpOpen(false);
      showToast(`Logged experiment "${created.title}"`, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to log experiment', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleDeleteGoal = async () => {
    if (!goal || !isAdmin || mutating) return;
    setMutating(true);
    try {
      await api.deleteGoal(goal.id);
      showToast(`Deleted "${goal.title}"`, 'info');
      handleBack();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete goal', 'danger');
    } finally {
      setMutating(false);
    }
  };

  const handleSelectEvidenceFilter = (next: EvidenceFilter) => {
    setEvidenceFilter(next);
    activeEvidenceFilterRef.current = next;
    void fetchFilteredEvidence(next);
  };

  const cardStyle = {
    backgroundColor: colors.surface,
    borderRadius: radius.lg,
    borderCurve: 'continuous' as const,
    borderWidth: 1,
    borderColor: colors.border,
    padding: spacing.md,
    width: '100%' as const,
    minWidth: 0,
    gap: spacing.sm,
    overflow: 'hidden' as const,
  };

  const subCardStyle = {
    backgroundColor: colors.surfaceMuted,
    borderRadius: radius.md,
    borderCurve: 'continuous' as const,
    borderWidth: 1,
    borderColor: colors.borderSubtle,
    padding: spacing.md,
    width: '100%' as const,
    minWidth: 0,
    gap: spacing.sm,
    overflow: 'hidden' as const,
  };

  const canEditBudgetAndCadence = Boolean(
    goal && (isAdmin || (canWrite && goal.status === 'draft')),
  );
  const canEditSteeringFocus = Boolean(
    isAdmin && goal && goal.status !== 'archived' && goal.status !== 'met',
  );
  const canEditAutonomy = Boolean(isAdmin && goal?.autonomy);
  const canOpenSettings = canEditBudgetAndCadence || canEditAutonomy;
  const canRunActiveAdminActions = Boolean(isAdmin && goal?.status === 'active');
  const canOpenThread = Boolean(goal?.thread_id);
  const canPause = Boolean(canWrite && goal?.status === 'active');
  const canActivate = Boolean(
    isAdmin &&
      goal &&
      (goal.status === 'draft' || goal.status === 'paused' || goal.status === 'stalled'),
  );
  const hasPrimaryActions = canRunActiveAdminActions || canOpenThread;
  const hasLifecycleActions = canActivate || canPause;
  const hasGoalActions = hasPrimaryActions || hasLifecycleActions;
  const anyHeaderActionBusy = Boolean(
    startingMeetingId || triggeringPlan || runningCheckin,
  );
  const canMarkMet = Boolean(
    isAdmin &&
      goal &&
      (goal.status === 'active' || goal.status === 'paused' || goal.status === 'stalled'),
  );
  const canArchive = Boolean(isAdmin && goal && goal.status !== 'archived');
  const resolvedActionsMenuTop = actionsMenuTop ?? insets.top + spacing.sm + 36 + 8;
  const popoverShadow =
    Platform.OS === 'web'
      ? { boxShadow: colors.shadowCard }
      : {
          shadowColor: '#000',
          shadowOpacity: colors.mode === 'dark' ? 0.45 : 0.16,
          shadowRadius: 16,
          shadowOffset: { width: 0, height: 8 },
          elevation: 12,
        };

  const checklistStepTextById = useMemo(() => {
    const map = new Map<string, string>();
    for (const step of goal?.checklist ?? []) {
      map.set(step.id, step.text);
    }
    return map;
  }, [goal?.checklist]);

  const overviewAttentionCount =
    pendingSubmissions.length + (workSummary?.humanItems.length ?? 0);
  const tabItems: { key: GoalDetailTab; label: string; icon: IconName; count?: number; dot?: boolean }[] = [
    {
      key: 'overview',
      label: 'Overview',
      icon: 'layers',
      count: overviewAttentionCount > 0 ? overviewAttentionCount : undefined,
    },
    {
      key: 'work',
      label: 'Work',
      icon: 'board',
      count: workSummary ? workSummary.allItems.length + workSummary.linkedMilestones.length : undefined,
    },
    {
      key: 'meetings',
      label: 'Meetings',
      icon: 'message',
      count: meetings.length > 0 ? meetings.length : undefined,
      dot: Boolean(activeMeeting),
    },
    {
      key: 'experiments',
      label: 'Experiments',
      icon: 'sparkles',
      count: experiments.length > 0 ? experiments.length : undefined,
    },
  ];

  const budgetRatio = turnBurn?.budgetRatioPct ?? 0;
  const budgetBarColor =
    budgetRatio >= 100 ? colors.danger : budgetRatio >= 80 ? colors.warning : colors.accent;

  const firstEnabledConfig = meetingConfigs.find((c) => c.enabled);

  // Picker candidates for Link Picker modal.
  const pickerCandidates: { id: string; title: string; subtitle: string }[] =
    linkKind === 'milestone'
      ? projectMilestones.map((m) => ({ id: m.id, title: m.title, subtitle: m.status }))
      : linkKind === 'thread'
        ? linkableProjectThreads.map((t) => ({ id: t.id, title: t.title, subtitle: t.category }))
        : projectItems
            .filter((i) => !i.archived_at)
            .map((i) => ({
              id: i.id,
              title: i.pr_number ? `PR #${i.pr_number} · ${i.title}` : i.title,
              subtitle: formatStatusLabel(i.status),
            }));

  const renderStepSubmissionCard = (sub: GoalStepSubmission) => {
    const submitter = agentById.get(sub.submitted_by.toLowerCase());
    const busy = decidingSubmissionId === sub.id;
    const isIterating = iteratingSubmissionId === sub.id;

    return (
      <View
        key={sub.id}
        style={{
          padding: spacing.sm + 2,
          borderRadius: radius.md,
          backgroundColor: colors.warningSoft,
          borderWidth: 1,
          borderColor: colors.warningBorder,
          gap: spacing.xs + 2,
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
            <Avatar
              name={submitter?.display_name || sub.submitted_by}
              agentId={sub.submitted_by}
              avatarUrl={submitter?.avatar_url}
              size={20}
            />
            <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700', flexShrink: 1 }]}>
              {`${submitter?.display_name || sub.submitted_by} submitted for sign-off`}
            </Text>
          </View>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {formatRelativeTime(sub.created_at)}
          </Text>
        </View>

        {sub.summary ? (
          <Text style={[typography.subhead, { color: colors.text }]}>{sub.summary}</Text>
        ) : null}

        {sub.proof ? (
          <View
            style={{
              padding: spacing.sm,
              borderRadius: radius.sm,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
            }}
          >
            <Text style={[typography.caption, typography.mono, { color: colors.textSecondary }]}>
              {sub.proof}
            </Text>
          </View>
        ) : null}

        {sub.item_ids.length > 0 ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
            {sub.item_ids.map((iid) => {
              const linkedItem = projectItems.find((i) => i.id === iid);
              return (
                <Pressable
                  key={iid}
                  accessibilityRole="link"
                  onPress={() => router.push(`/item/${encodeURIComponent(iid)}`)}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 4,
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 3,
                    borderRadius: radius.full,
                    backgroundColor: colors.surface,
                    borderWidth: 1,
                    borderColor: colors.border,
                  }}
                >
                  <Icon name="code-branch" size={11} color={colors.accent} />
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                    {linkedItem
                      ? linkedItem.pr_number
                        ? `PR #${linkedItem.pr_number}`
                        : linkedItem.title.slice(0, 28)
                      : iid.slice(0, 8)}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        ) : null}

        {isAdmin ? (
          <View style={{ gap: spacing.xs, marginTop: 2 }}>
            {isIterating ? (
              <View style={{ gap: spacing.xs }}>
                <BridgeTextInput
                  accessibilityLabel="Iteration feedback"
                  value={iterationFeedback}
                  onChangeText={setIterationFeedback}
                  placeholder="What should change before verifying this step?"
                  placeholderTextColor={colors.textMuted}
                  multiline
                  editable={!busy}
                  style={{
                    minHeight: 62,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.surface,
                    color: colors.text,
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: spacing.xs + 2,
                    fontSize: 13,
                    textAlignVertical: 'top',
                  }}
                />
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                  <Pressable
                    accessibilityRole="button"
                    disabled={busy}
                    onPress={() =>
                      void handleDecideStepSubmission(sub, 'iterate', iterationFeedback)
                    }
                    style={({ pressed }) => ({
                      minHeight: 34,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      backgroundColor: colors.warning,
                      justifyContent: 'center',
                      opacity: busy ? 0.5 : pressed ? 0.85 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      {busy ? 'Sending…' : 'Send Feedback'}
                    </Text>
                  </Pressable>
                  <Pressable
                    accessibilityRole="button"
                    disabled={busy}
                    onPress={() => {
                      setIteratingSubmissionId(null);
                      setIterationFeedback('');
                    }}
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
              </View>
            ) : (
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={`Verify and check off step ${sub.checklist_item_id}`}
                  disabled={busy}
                  onPress={() => void handleDecideStepSubmission(sub, 'approve')}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.success,
                    opacity: busy ? 0.5 : pressed ? 0.85 : 1,
                  })}
                >
                  {busy ? (
                    <BridgeLoader size={12} color={colors.onAccent} />
                  ) : (
                    <Icon name="check" size={13} color={colors.onAccent} />
                  )}
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Verify &amp; Check Off
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  disabled={busy}
                  onPress={() => {
                    setIteratingSubmissionId(sub.id);
                    setIterationFeedback('');
                  }}
                  style={({ pressed }) => ({
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.surface,
                    justifyContent: 'center',
                    opacity: busy ? 0.5 : pressed ? 0.78 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    Request Iteration
                  </Text>
                </Pressable>
                {sub.approval_id ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={busy}
                    onPress={() => void handleDecideStepSubmission(sub, 'defer')}
                    style={({ pressed }) => ({
                      minHeight: 34,
                      paddingHorizontal: spacing.sm + 2,
                      borderRadius: radius.sm,
                      justifyContent: 'center',
                      opacity: busy ? 0.5 : pressed ? 0.7 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                      Defer
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            )}
          </View>
        ) : null}
      </View>
    );
  };

  const renderWorkItemRow = (item: WorkItem, opts?: { hideMilestoneBadge?: boolean }) => {
    if (!goal || !workSummary) return null;
    const isDirect = workSummary.directItemIds.has(item.id);
    const originMilestone =
      !opts?.hideMilestoneBadge && item.milestone_id && workSummary.milestoneItemIds.has(item.id)
        ? milestoneById.get(item.milestone_id)
        : undefined;
    const stepId =
      workSummary.checklistStepByTarget.get(`item:${item.id}`) ??
      (item.milestone_id
        ? workSummary.checklistStepByTarget.get(`milestone:${item.milestone_id}`)
        : undefined);
    const stepLabel = stepId ? checklistStepTextById.get(stepId) : undefined;
    const itemRun = workSummary.liveRuns.find(
      (r) =>
        r.scope_key === `item:${item.id}` ||
        (typeof item.pr_number === 'number' && r.scope_key === `pr:${item.pr_number}`),
    );
    const assignee = item.assignee_id ? agentById.get(item.assignee_id.toLowerCase()) : undefined;
    const directLink = isDirect
      ? goal.links.find((l) => l.target_kind === 'item' && l.target_id === item.id)
      : undefined;
    const openBlockersCount = countOpenBlockers(item, itemsById);
    const isOpenItem = !isWorkItemDone(item);
    const isHumanFlagged = Boolean(item.needs_human);
    const togglingThisItem = togglingNeedsHumanId === item.id;

    return (
      <View
        key={item.id}
        style={{
          padding: spacing.sm + 2,
          borderRadius: radius.md,
          backgroundColor: colors.surface,
          borderWidth: 1,
          borderColor:
            isHumanFlagged && isOpenItem
              ? colors.warningBorder
              : itemRun
                ? colors.accentBorder
                : colors.borderSubtle,
          gap: 6,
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
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 5,
              flex: 1,
              minWidth: 0,
            }}
          >
            <Badge label={formatStatusLabel(item.status)} tone={itemStatusTone(item.status)} />
            <Badge label={item.priority} tone={priorityTone(item.priority)} />
            {isHumanFlagged ? (
              <Badge label="Needs Human" tone="warning" icon="user" />
            ) : null}
            {openBlockersCount > 0 ? (
              <Badge label={`Blocked by ${openBlockersCount}`} tone="danger" icon="lock" />
            ) : null}
            {item.pr_number ? (
              <Badge label={`PR #${item.pr_number}`} tone="accent" icon="code-branch" mono />
            ) : null}
            {originMilestone ? (
              <Badge label={`via ${originMilestone.title}`} tone="muted" icon="layers" />
            ) : null}
            {stepLabel ? (
              <Badge label={`Step: ${stepLabel.slice(0, 24)}`} tone="accent" icon="check-circle" />
            ) : null}
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
            {canWrite && isOpenItem ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={
                  isHumanFlagged
                    ? `Return ${item.title} to Auto-Drive`
                    : `Mark ${item.title} as Needs Human`
                }
                disabled={Boolean(togglingNeedsHumanId)}
                onPress={() => void handleToggleNeedsHuman(item)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 26,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: isHumanFlagged ? colors.accentBorder : colors.warningBorder,
                  backgroundColor: isHumanFlagged ? colors.accentSoft : colors.warningSoft,
                  opacity: Boolean(togglingNeedsHumanId) ? 0.5 : pressed ? 0.78 : 1,
                })}
              >
                {togglingThisItem ? (
                  <BridgeLoader
                    size={10}
                    color={isHumanFlagged ? colors.accent : colors.warning}
                  />
                ) : (
                  <Icon
                    name={isHumanFlagged ? 'now' : 'user'}
                    size={11}
                    color={isHumanFlagged ? colors.accent : colors.warning}
                  />
                )}
                <Text
                  style={[
                    typography.caption,
                    {
                      color: isHumanFlagged ? colors.accent : colors.warning,
                      fontWeight: '700',
                      fontSize: 11,
                    },
                  ]}
                >
                  {isHumanFlagged ? 'Auto-Drive' : 'Needs Human'}
                </Text>
              </Pressable>
            ) : null}
            {directLink && canWrite ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Remove link ${item.title}`}
                disabled={mutating}
                onPress={() => void handleRemoveLink(directLink)}
                style={({ pressed }) => ({ padding: 4, opacity: pressed ? 0.6 : 1 })}
              >
                <Icon name="close" size={14} color={colors.textMuted} />
              </Pressable>
            ) : null}
          </View>
        </View>

        <Pressable
          accessibilityRole="link"
          onPress={() => router.push(`/item/${encodeURIComponent(item.id)}`)}
          style={({ pressed }) => ({ gap: 4, opacity: pressed ? 0.78 : 1 })}
        >
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
            {item.title}
          </Text>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              {item.assignee_id ? (
                <>
                  <Avatar
                    name={assignee?.display_name || item.assignee_id}
                    agentId={item.assignee_id}
                    avatarUrl={assignee?.avatar_url}
                    size={16}
                  />
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {assignee?.display_name || item.assignee_id}
                  </Text>
                </>
              ) : (
                <Text style={[typography.caption, { color: colors.textMuted }]}>Unassigned</Text>
              )}
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                {`· ${formatRelativeTime(item.updated_at)}`}
              </Text>
            </View>
            {itemRun ? (
              <ActiveRunPill
                run={itemRun}
                agentLabel={agentLabelById.get(itemRun.agent_id.toLowerCase())}
                onPress={(runId) => openRunInspector(runId)}
              />
            ) : null}
          </View>
        </Pressable>
      </View>
    );
  };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Sticky Fullscreen Mission Control Header */}
      <View
        style={{
          paddingTop: insets.top,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          zIndex: 20,
        }}
      >
        <View
          style={{
            paddingHorizontal: isDesktop ? spacing.lg : spacing.md,
            paddingTop: spacing.sm,
            paddingBottom: spacing.sm,
            gap: spacing.sm,
          }}
        >
          {/* Row 1: Back + Title/Badges + Settings gear */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="All Goals"
              onPress={handleBack}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 36,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.surfaceRaised,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Icon name="chevron-left" size={14} color={colors.text} />
              <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                All Goals
              </Text>
            </Pressable>

            {goal ? (
              <View
                style={{
                  flex: 1,
                  minWidth: 0,
                  flexDirection: 'row',
                  alignItems: 'center',
                  flexWrap: 'wrap',
                  gap: 6,
                }}
              >
                <Badge label={goalStatusLabel(goal.status)} tone={goalStatusTone(goal.status)} />
                {goal.autonomy ? (
                  <Badge
                    label={goalAutonomyLevelLabel(normalizedAutonomy.autonomy_level)}
                    tone={goalAutonomyLevelTone(normalizedAutonomy.autonomy_level)}
                    icon="shield"
                  />
                ) : null}
                <Badge label={goalCadenceLabel(goal.checkin_cadence)} tone="muted" icon="clock" />
                {goal.verify_suite ? (
                  <Badge label={`suite: ${goal.verify_suite}`} tone="accent" mono />
                ) : null}
              </View>
            ) : (
              <View style={{ flex: 1 }} />
            )}

            {goal && (hasGoalActions || canOpenSettings) ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm,
                  flexShrink: 0,
                }}
              >
                {hasGoalActions ? (
                  <View ref={actionsButtonRef} collapsable={false}>
                    <Pressable
                      accessibilityRole="button"
                      accessibilityLabel="Goal actions"
                      accessibilityState={{ expanded: actionsMenuOpen }}
                      hitSlop={4}
                      onPress={handleOpenActionsMenu}
                      style={({ pressed }) => ({
                        width: 36,
                        height: 36,
                        alignItems: 'center',
                        justifyContent: 'center',
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor:
                          actionsMenuOpen || pressed ? colors.accentBorder : colors.border,
                        backgroundColor:
                          actionsMenuOpen || pressed ? colors.accentSoft : colors.surfaceRaised,
                      })}
                    >
                      <Icon
                        name="more"
                        size={17}
                        color={actionsMenuOpen ? colors.accent : colors.textSecondary}
                      />
                      {anyHeaderActionBusy && !actionsMenuOpen ? (
                        <View
                          pointerEvents="none"
                          style={{
                            position: 'absolute',
                            top: 5,
                            right: 5,
                            width: 6,
                            height: 6,
                            borderRadius: 3,
                            backgroundColor: colors.accent,
                          }}
                        />
                      ) : null}
                    </Pressable>
                  </View>
                ) : null}

                {canOpenSettings ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Goal settings"
                    hitSlop={4}
                    onPress={() => {
                      selectionHaptic();
                      setSettingsOpen(true);
                    }}
                    style={({ pressed }) => ({
                      width: 36,
                      height: 36,
                      alignItems: 'center',
                      justifyContent: 'center',
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor:
                        settingsOpen || pressed ? colors.accentBorder : colors.border,
                      backgroundColor:
                        settingsOpen || pressed ? colors.accentSoft : colors.surfaceRaised,
                    })}
                  >
                    <Icon
                      name="settings"
                      size={17}
                      filled={settingsOpen}
                      color={settingsOpen ? colors.accent : colors.textSecondary}
                    />
                  </Pressable>
                ) : null}
              </View>
            ) : null}
          </View>

          {goal ? (
            <>
              {/* Title */}
              <Text style={[typography.title, { color: colors.text }]} numberOfLines={2}>
                {goal.title}
              </Text>

              {/* Live Mission Control Status Strip + Daily Turn Burn Mini-Bar + Per-Agent Chips */}
              {missionState ? (
                <View
                  style={{
                    gap: 6,
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: spacing.xs + 3,
                    borderRadius: radius.md,
                    backgroundColor: colors.surfaceMuted,
                    borderWidth: 1,
                    borderColor: activeMeeting ? colors.accentBorder : colors.borderSubtle,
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
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                        flex: 1,
                        minWidth: 160,
                      }}
                    >
                      <Badge
                        label={missionState.label}
                        tone={missionState.tone}
                        icon={missionState.icon}
                      />
                      {missionState.detail ? (
                        <Text
                          numberOfLines={1}
                          style={[typography.caption, { color: colors.textSecondary, flexShrink: 1 }]}
                        >
                          {missionState.detail}
                        </Text>
                      ) : null}
                    </View>

                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: spacing.xs,
                        minWidth: 150,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          { color: colors.textSecondary, fontWeight: '600', fontSize: 11.5 },
                        ]}
                      >
                        {`${turnsUsedToday}/${goal.daily_turn_budget} turns`}
                      </Text>
                      <View
                        style={{
                          width: 64,
                          height: 6,
                          borderRadius: radius.full,
                          backgroundColor: colors.neutralSoft,
                          overflow: 'hidden',
                        }}
                      >
                        <View
                          style={{
                            height: '100%',
                            width: `${budgetRatio}%`,
                            borderRadius: radius.full,
                            backgroundColor: budgetBarColor,
                          }}
                        />
                      </View>
                    </View>
                  </View>

                  {turnBurn && turnBurn.byAgent.length > 0 ? (
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: 6,
                      }}
                    >
                      {turnBurn.byAgent.map((entry) => {
                        const profile = agentById.get(entry.agent_id.toLowerCase());
                        const label = profile?.display_name || entry.agent_id;
                        return (
                          <View
                            key={entry.agent_id}
                            accessibilityLabel={`${entry.agent_id}: ${entry.turns} turns today`}
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: 5,
                              paddingLeft: 4,
                              paddingRight: 8,
                              paddingVertical: 2,
                              borderRadius: radius.full,
                              backgroundColor: colors.surface,
                              borderWidth: 1,
                              borderColor: colors.borderSubtle,
                            }}
                          >
                            <Avatar
                              name={label}
                              agentId={entry.agent_id}
                              avatarUrl={profile?.avatar_url}
                              size={15}
                              online={profile?.online}
                            />
                            <Text
                              numberOfLines={1}
                              style={[
                                typography.caption,
                                typography.tabular,
                                { color: colors.textSecondary, fontWeight: '600', fontSize: 11.5 },
                              ]}
                            >
                              {`${label} ${entry.turns}`}
                            </Text>
                          </View>
                        );
                      })}
                    </View>
                  ) : null}
                </View>
              ) : null}

              {/* First-Class 4-Tab Segmented Switcher */}
              <View
                accessibilityRole="tablist"
                style={{
                  flexDirection: 'row',
                  backgroundColor: colors.canvas,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  padding: 3,
                  gap: 3,
                  borderWidth: 1,
                  borderColor: colors.border,
                }}
              >
                {tabItems.map((tab) => {
                  const active = activeTab === tab.key;
                  return (
                    <Pressable
                      key={tab.key}
                      accessibilityRole="tab"
                      accessibilityLabel={tab.label}
                      accessibilityState={{ selected: active }}
                      aria-selected={active}
                      onPress={() => {
                        if (active) return;
                        selectionHaptic();
                        setActiveTab(tab.key);
                      }}
                      style={({ pressed }) => ({
                        flex: 1,
                        minHeight: 36,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 5,
                        paddingHorizontal: spacing.xs + 2,
                        borderRadius: radius.sm,
                        borderCurve: 'continuous',
                        backgroundColor: active ? colors.accentSoft : 'transparent',
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : 'transparent',
                        opacity: pressed && !active ? 0.75 : 1,
                      })}
                    >
                      {isDesktop ? (
                        <Icon
                          name={tab.icon}
                          size={13}
                          color={active ? colors.accent : colors.textSecondary}
                        />
                      ) : null}
                      <Text
                        numberOfLines={1}
                        style={[
                          typography.caption,
                          {
                            color: active ? colors.accent : colors.textSecondary,
                            fontWeight: active ? '700' : '600',
                            fontSize: 12.5,
                          },
                        ]}
                      >
                        {tab.label}
                      </Text>
                      {tab.dot ? (
                        <View
                          style={{
                            width: 7,
                            height: 7,
                            borderRadius: 4,
                            backgroundColor: colors.success,
                          }}
                        />
                      ) : typeof tab.count === 'number' ? (
                        <View
                          style={{
                            minWidth: 18,
                            height: 16,
                            paddingHorizontal: 4,
                            borderRadius: radius.full,
                            backgroundColor: active ? colors.accent : colors.neutralSoft,
                            alignItems: 'center',
                            justifyContent: 'center',
                          }}
                        >
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              {
                                fontSize: 10.5,
                                fontWeight: '700',
                                color: active ? colors.onAccent : colors.textMuted,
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
            </>
          ) : null}
        </View>
      </View>

      {/* Scrollable Tab Content */}
      <BridgeRefreshScrollView
        contentInsetAdjustmentBehavior="automatic"
        refreshing={refreshing}
        onRefresh={handleRefresh}
        style={{ flex: 1 }}
        contentContainerStyle={{
          padding: isDesktop ? spacing.lg : spacing.md,
          paddingBottom: spacing.xxl + insets.bottom + 24,
          gap: spacing.md,
          width: '100%',
          maxWidth: 1120,
          alignSelf: 'center',
        }}
      >
        {loading && !goal ? (
          <View style={[cardStyle, { alignItems: 'center', padding: spacing.xxl }]}>
            <BridgeLoader size={26} />
            <Text style={[typography.caption, { color: colors.textMuted }]}>Loading goal…</Text>
          </View>
        ) : loadError && !goal ? (
          <View style={[cardStyle, { alignItems: 'center', padding: spacing.xl }]}>
            <Icon name="alert" size={24} color={colors.warning} />
            <Text style={[typography.subhead, { color: colors.text, textAlign: 'center' }]}>
              {loadError}
            </Text>
            <Pressable
              accessibilityRole="button"
              onPress={() => void fetchDetail()}
              style={{
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.surfaceRaised,
                justifyContent: 'center',
              }}
            >
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                Retry
              </Text>
            </Pressable>
          </View>
        ) : goal && workSummary ? (
          <>
            {/* ================= TAB 1: OVERVIEW ================= */}
            {activeTab === 'overview' ? (
              <View
                style={{
                  flexDirection: isDesktop ? 'row' : 'column',
                  alignItems: 'stretch',
                  gap: spacing.md,
                }}
              >
                {/* Main Column */}
                <View style={{ flex: isDesktop ? 1.55 : undefined, gap: spacing.md, minWidth: 0 }}>
                  {/* Editable Steering Focus Card */}
                  {goal.steering_focus || canEditSteeringFocus || editingSteeringFocus ? (
                    <View
                      style={[
                        cardStyle,
                        goal.steering_focus
                          ? {
                              backgroundColor: colors.accentSoft,
                              borderColor: colors.accentBorder,
                            }
                          : undefined,
                      ]}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          justifyContent: 'space-between',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
                          <Icon
                            name="pin"
                            size={13}
                            color={goal.steering_focus ? colors.accent : colors.textMuted}
                          />
                          <Text
                            style={[
                              typography.caption,
                              {
                                color: goal.steering_focus ? colors.accent : colors.textMuted,
                                fontWeight: '700',
                              },
                            ]}
                          >
                            STEERING FOCUS
                          </Text>
                        </View>
                        {canEditSteeringFocus && !editingSteeringFocus ? (
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel={goal.steering_focus ? 'Edit Steering Focus' : 'Set Focus'}
                            onPress={() => {
                              setSteeringFocusDraft(goal.steering_focus ?? '');
                              setEditingSteeringFocus(true);
                            }}
                            style={({ pressed }) => ({
                              flexDirection: 'row',
                              alignItems: 'center',
                              gap: 4,
                              paddingHorizontal: spacing.sm + 2,
                              paddingVertical: 4,
                              borderRadius: radius.full,
                              borderWidth: 1,
                              borderColor: goal.steering_focus ? colors.accentBorder : colors.border,
                              backgroundColor: colors.surface,
                              opacity: pressed ? 0.78 : 1,
                            })}
                          >
                            <Icon name="edit" size={11} color={colors.accent} />
                            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                              {goal.steering_focus ? 'Edit' : 'Set Focus'}
                            </Text>
                          </Pressable>
                        ) : null}
                      </View>

                      {editingSteeringFocus ? (
                        <View style={{ gap: spacing.xs + 2 }}>
                          <BridgeTextInput
                            accessibilityLabel="Steering focus"
                            value={steeringFocusDraft}
                            onChangeText={(text) =>
                              setSteeringFocusDraft(text.slice(0, MAX_GOAL_STEERING_FOCUS_CHARS))
                            }
                            maxLength={MAX_GOAL_STEERING_FOCUS_CHARS}
                            multiline
                            editable={!savingSteeringFocus}
                            placeholder="e.g. Focus on core physics before secondary features; skip hardware-only checks"
                            placeholderTextColor={colors.textMuted}
                            style={{
                              minHeight: 74,
                              borderRadius: radius.sm,
                              borderWidth: 1,
                              borderColor: colors.accentBorder,
                              backgroundColor: colors.surface,
                              color: colors.text,
                              paddingHorizontal: spacing.sm + 2,
                              paddingVertical: spacing.xs + 2,
                              fontSize: 13.5,
                              textAlignVertical: 'top',
                            }}
                          />
                          <View
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              flexWrap: 'wrap',
                              gap: spacing.xs,
                            }}
                          >
                            <Text
                              style={[
                                typography.caption,
                                typography.tabular,
                                { color: colors.textMuted, fontSize: 11 },
                              ]}
                            >
                              {`${steeringFocusDraft.length}/${MAX_GOAL_STEERING_FOCUS_CHARS}`}
                            </Text>
                            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                              {goal.steering_focus ? (
                                <Pressable
                                  accessibilityRole="button"
                                  accessibilityLabel="Clear"
                                  disabled={savingSteeringFocus}
                                  onPress={() => void handleClearSteeringFocus()}
                                  style={({ pressed }) => ({
                                    minHeight: 34,
                                    paddingHorizontal: spacing.md,
                                    borderRadius: radius.sm,
                                    borderWidth: 1,
                                    borderColor: colors.dangerBorder,
                                    backgroundColor: colors.dangerSoft,
                                    justifyContent: 'center',
                                    opacity: savingSteeringFocus ? 0.5 : pressed ? 0.78 : 1,
                                  })}
                                >
                                  <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                                    Clear
                                  </Text>
                                </Pressable>
                              ) : null}
                              <Pressable
                                accessibilityRole="button"
                                accessibilityLabel="Cancel"
                                disabled={savingSteeringFocus}
                                onPress={() => {
                                  setEditingSteeringFocus(false);
                                  setSteeringFocusDraft(goal.steering_focus ?? '');
                                }}
                                style={({ pressed }) => ({
                                  minHeight: 34,
                                  paddingHorizontal: spacing.md,
                                  borderRadius: radius.sm,
                                  borderWidth: 1,
                                  borderColor: colors.border,
                                  backgroundColor: colors.surface,
                                  justifyContent: 'center',
                                  opacity: savingSteeringFocus ? 0.5 : pressed ? 0.78 : 1,
                                })}
                              >
                                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                                  Cancel
                                </Text>
                              </Pressable>
                              <Pressable
                                accessibilityRole="button"
                                accessibilityLabel="Save Focus"
                                disabled={savingSteeringFocus || !steeringFocusDraft.trim()}
                                onPress={() => void handleSaveSteeringFocus()}
                                style={({ pressed }) => ({
                                  flexDirection: 'row',
                                  alignItems: 'center',
                                  gap: 5,
                                  minHeight: 34,
                                  paddingHorizontal: spacing.md,
                                  borderRadius: radius.sm,
                                  backgroundColor: colors.accent,
                                  justifyContent: 'center',
                                  opacity:
                                    savingSteeringFocus || !steeringFocusDraft.trim()
                                      ? 0.5
                                      : pressed
                                        ? 0.85
                                        : 1,
                                })}
                              >
                                {savingSteeringFocus ? (
                                  <BridgeLoader size={11} color={colors.onAccent} />
                                ) : null}
                                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                                  Save Focus
                                </Text>
                              </Pressable>
                            </View>
                          </View>
                        </View>
                      ) : goal.steering_focus ? (
                        <Text style={[typography.subhead, { color: colors.text, lineHeight: 21 }]}>
                          {goal.steering_focus}
                        </Text>
                      ) : (
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          Steer the crew&apos;s priorities or constraints without rewriting the goal statement.
                        </Text>
                      )}
                    </View>
                  ) : null}

                  {/* Your Turn (Human-Only / Device Tasks) Strip */}
                  {workSummary.humanItems.length > 0 ? (
                    <View
                      style={[
                        cardStyle,
                        {
                          backgroundColor: colors.warningSoft,
                          borderColor: colors.warningBorder,
                        },
                      ]}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          justifyContent: 'space-between',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: 6,
                            flex: 1,
                            minWidth: 0,
                          }}
                        >
                          <Icon name="user" size={14} color={colors.warning} />
                          <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                            {`Your Turn (${workSummary.humanItems.length})`}
                          </Text>
                          <Badge label="Needs Human" tone="warning" icon="alert" />
                        </View>
                      </View>
                      <Text style={[typography.caption, { color: colors.textSecondary }]}>
                        Auto-drive skips these until completed or handed back to agents.
                      </Text>

                      <View style={{ gap: spacing.xs }}>
                        {workSummary.humanItems.map((item) => {
                          const busyToggle = togglingNeedsHumanId === item.id;
                          return (
                            <View
                              key={`human:${item.id}`}
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                justifyContent: 'space-between',
                                flexWrap: 'wrap',
                                gap: spacing.xs,
                                padding: spacing.sm + 2,
                                borderRadius: radius.md,
                                backgroundColor: colors.surface,
                                borderWidth: 1,
                                borderColor: colors.warningBorder,
                              }}
                            >
                              <Pressable
                                accessibilityRole="link"
                                onPress={() => router.push(`/item/${encodeURIComponent(item.id)}`)}
                                style={({ pressed }) => ({
                                  flex: 1,
                                  minWidth: 160,
                                  gap: 4,
                                  opacity: pressed ? 0.78 : 1,
                                })}
                              >
                                <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
                                  <Badge
                                    label={formatStatusLabel(item.status)}
                                    tone={itemStatusTone(item.status)}
                                  />
                                  <Badge label={item.priority} tone={priorityTone(item.priority)} />
                                  {item.pr_number ? (
                                    <Badge
                                      label={`PR #${item.pr_number}`}
                                      tone="accent"
                                      icon="code-branch"
                                      mono
                                    />
                                  ) : null}
                                </View>
                                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                                  {item.title}
                                </Text>
                              </Pressable>

                              {canWrite ? (
                                <Pressable
                                  accessibilityRole="button"
                                  accessibilityLabel={`Hand back ${item.title} to agents`}
                                  disabled={Boolean(togglingNeedsHumanId)}
                                  onPress={() => void handleToggleNeedsHuman(item)}
                                  style={({ pressed }) => ({
                                    flexDirection: 'row',
                                    alignItems: 'center',
                                    gap: 4,
                                    minHeight: 30,
                                    paddingHorizontal: spacing.sm + 2,
                                    borderRadius: radius.full,
                                    borderWidth: 1,
                                    borderColor: colors.accentBorder,
                                    backgroundColor: colors.accentSoft,
                                    opacity: Boolean(togglingNeedsHumanId) ? 0.5 : pressed ? 0.78 : 1,
                                  })}
                                >
                                  {busyToggle ? (
                                    <BridgeLoader size={10} color={colors.accent} />
                                  ) : (
                                    <Icon name="now" size={11} color={colors.accent} />
                                  )}
                                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                                    Hand to Agents
                                  </Text>
                                </Pressable>
                              ) : null}
                            </View>
                          );
                        })}
                      </View>
                    </View>
                  ) : null}

                  {/* Progress Hero */}
                  <View style={cardStyle}>
                    <View
                      style={{
                        flexDirection: 'row',
                        justifyContent: 'space-between',
                        alignItems: 'baseline',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text style={[typography.headline, typography.tabular, { color: colors.text }]}>
                        {formatGoalHeadlineValue(goal)}
                      </Text>
                      <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                        {formatGoalTargetText(goal)}
                      </Text>
                    </View>

                    <View
                      style={{
                        height: 9,
                        borderRadius: radius.full,
                        backgroundColor: colors.neutralSoft,
                        overflow: 'hidden',
                        width: '100%',
                      }}
                    >
                      <View
                        style={{
                          height: '100%',
                          width: `${goal.progress_pct ?? 0}%`,
                          borderRadius: radius.full,
                          backgroundColor: goal.status === 'paused' ? colors.warning : colors.accent,
                        }}
                      />
                    </View>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {formatGoalProgressNote(goal)}
                    </Text>

                    {goal.kind === 'checklist' ? (
                      <View style={{ gap: spacing.sm, marginTop: spacing.xs }}>
                        <View
                          style={{
                            flexDirection: 'row',
                            justifyContent: 'space-between',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                            QUALITATIVE CHECKLIST
                          </Text>
                          <Badge
                            label={`${goal.checklist.filter((c) => c.done).length}/${goal.checklist.length} verified`}
                            tone="accent"
                          />
                        </View>

                        {goal.checklist.length === 0 ? (
                          <Text style={[typography.caption, { color: colors.textMuted }]}>
                            No checklist steps defined yet.
                          </Text>
                        ) : (
                          goal.checklist.map((step) => {
                            const stepSubs = pendingSubmissionsByStepId.get(step.id) ?? [];
                            const stepProgress = checklistProgressByStepId[step.id];
                            return (
                              <View key={step.id} style={{ gap: spacing.xs }}>
                                <Pressable
                                  accessibilityRole="checkbox"
                                  accessibilityState={{ checked: step.done, disabled: !isAdmin || mutating }}
                                  aria-checked={step.done}
                                  disabled={!isAdmin || mutating}
                                  onPress={() => void handleToggleChecklist(step.id)}
                                  style={({ pressed }) => ({
                                    flexDirection: 'row',
                                    alignItems: 'flex-start',
                                    gap: spacing.sm,
                                    padding: spacing.sm + 2,
                                    borderRadius: radius.md,
                                    backgroundColor: colors.surfaceMuted,
                                    borderWidth: 1,
                                    borderColor: step.done
                                      ? colors.successBorder
                                      : stepSubs.length > 0
                                        ? colors.warningBorder
                                        : colors.borderSubtle,
                                    opacity: pressed ? 0.78 : 1,
                                  })}
                                >
                                  <Icon
                                    name={step.done ? 'check-circle' : 'clock'}
                                    size={17}
                                    color={step.done ? colors.success : colors.textMuted}
                                  />
                                  <View style={{ flex: 1, minWidth: 0, gap: 5 }}>
                                    <View
                                      style={{
                                        flexDirection: 'row',
                                        alignItems: 'center',
                                        flexWrap: 'wrap',
                                        gap: 6,
                                      }}
                                    >
                                      <Text
                                        style={[
                                          typography.subhead,
                                          {
                                            color: step.done ? colors.textMuted : colors.text,
                                            textDecorationLine: step.done ? 'line-through' : 'none',
                                            flexShrink: 1,
                                          },
                                        ]}
                                      >
                                        {step.text}
                                      </Text>
                                      {stepSubs.length > 0 && !step.done ? (
                                        <Badge label="Sign-off ready" tone="warning" icon="alert" />
                                      ) : null}
                                    </View>
                                    {step.proof ? (
                                      <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                                        {step.proof}
                                      </Text>
                                    ) : null}
                                    {stepProgress && stepProgress.total > 0 ? (
                                      <View style={{ gap: 5, marginTop: 2 }}>
                                        <View
                                          style={{
                                            height: 5,
                                            borderRadius: radius.full,
                                            backgroundColor: colors.neutralSoft,
                                            overflow: 'hidden',
                                            width: '100%',
                                          }}
                                        >
                                          <View
                                            style={{
                                              height: '100%',
                                              width: `${stepProgress.pct}%`,
                                              borderRadius: radius.full,
                                              backgroundColor: stepProgress.allMerged
                                                ? colors.success
                                                : colors.accent,
                                            }}
                                          />
                                        </View>
                                        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                                          <Badge
                                            label={stepProgress.summaryLabel}
                                            tone={
                                              stepProgress.allMerged
                                                ? 'success'
                                                : stepProgress.blocked > 0
                                                  ? 'warning'
                                                  : 'accent'
                                            }
                                            icon={stepProgress.allMerged ? 'check-circle' : 'board'}
                                          />
                                        </View>
                                      </View>
                                    ) : null}
                                  </View>
                                </Pressable>
                                {stepSubs.map(renderStepSubmissionCard)}
                              </View>
                            );
                          })
                        )}

                        {/* Any pending submissions referencing a step id outside current list */}
                        {pendingSubmissions
                          .filter((s) => !checklistStepTextById.has(s.checklist_item_id))
                          .map(renderStepSubmissionCard)}

                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {isAdmin
                            ? 'Tap a step to verify manually, or approve agent submissions inline.'
                            : 'Only an admin can verify qualitative checklist steps.'}
                        </Text>
                      </View>
                    ) : (
                      <View style={{ gap: spacing.sm, marginTop: spacing.xs }}>
                        <View
                          style={{
                            flexDirection: 'row',
                            justifyContent: 'space-between',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                            {(goal.metric_name || 'METRIC').toUpperCase()} TREND
                          </Text>
                          <Badge
                            label={`Base ${formatMetricValue(goal.baseline_value, goal.metric_unit)} → ${formatMetricValue(goal.current_value, goal.metric_unit)}`}
                            tone="accent"
                          />
                        </View>
                        <GoalsTrendChart goal={goal} evidence={evidence} />
                      </View>
                    )}
                  </View>

                  {/* Compact Visual Proof & Renders Strip (when >=1 proof attachment exists) */}
                  {proofItems.length > 0 ? (
                    <GoalProofGallery
                      items={proofItems}
                      agentLabelById={agentLabelById}
                      variant="compact"
                      onViewAll={() => setActiveTab('experiments')}
                    />
                  ) : null}

                  {/* Statement & Constraints */}
                  <View style={cardStyle}>
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      STATEMENT &amp; CONSTRAINTS
                    </Text>
                    <Text style={[typography.subhead, { color: colors.textSecondary, lineHeight: 21 }]}>
                      {goal.statement || 'No statement recorded yet.'}
                    </Text>
                  </View>

                  {/* Quick Recent Highlights */}
                  <View style={cardStyle}>
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      RECENT HIGHLIGHTS
                    </Text>

                    {workSummary.liveRuns.length > 0 ? (
                      <View style={subCardStyle}>
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                          LIVE AGENT ACTIVITY
                        </Text>
                        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                          {workSummary.liveRuns.slice(0, 4).map((run) => (
                            <ActiveRunPill
                              key={run.id}
                              run={run}
                              agentLabel={agentLabelById.get(run.agent_id.toLowerCase())}
                              onPress={(runId) => openRunInspector(runId)}
                            />
                          ))}
                        </View>
                        <Text style={[typography.caption, { color: colors.textSecondary }]}>
                          {`Working on ${resolveGoalRunTargetLabel(workSummary.liveRuns[0], goal, projectItems, meetings)}`}
                        </Text>
                      </View>
                    ) : null}

                    {pastMeetings[0] ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => {
                          const tid = pastMeetings[0].transcript_thread_id;
                          if (tid) router.push(`/thread/${encodeURIComponent(tid)}`);
                          else setActiveTab('meetings');
                        }}
                        style={({ pressed }) => [subCardStyle, { opacity: pressed ? 0.8 : 1 }]}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            justifyContent: 'space-between',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                            {`Latest Meeting: ${pastMeetings[0].title}`}
                          </Text>
                          <Badge
                            label={goalMeetingStatusLabel(pastMeetings[0].status)}
                            tone={goalMeetingStatusTone(pastMeetings[0].status)}
                          />
                        </View>
                        <Text numberOfLines={3} style={[typography.caption, { color: colors.textSecondary }]}>
                          {pastMeetings[0].recap?.summary ||
                            `Completed ${formatRelativeTime(pastMeetings[0].completed_at || pastMeetings[0].started_at)} · ${pastMeetings[0].turns_taken} turns`}
                        </Text>
                      </Pressable>
                    ) : null}

                    {evidence[0] ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setActiveTab('experiments')}
                        style={({ pressed }) => [subCardStyle, { opacity: pressed ? 0.8 : 1 }]}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            justifyContent: 'space-between',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                            Latest Evidence
                          </Text>
                          <Badge
                            label={goalEvidenceSourceLabel(evidence[0].source)}
                            tone={
                              evidence[0].source === 'hub_measured'
                                ? 'success'
                                : evidence[0].source === 'hypothesis'
                                  ? 'warning'
                                  : 'accent'
                            }
                          />
                        </View>
                        <Text numberOfLines={2} style={[typography.caption, { color: colors.textSecondary }]}>
                          {evidence[0].summary ||
                            (evidence[0].source === 'checklist'
                              ? 'Checklist updated'
                              : formatMetricValue(evidence[0].value, goal.metric_unit))}
                        </Text>
                      </Pressable>
                    ) : null}

                    {workSummary.liveRuns.length === 0 && !pastMeetings[0] && !evidence[0] ? (
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        No meetings, live runs, or evidence yet. Start a meeting or activate the goal to kick off planning.
                      </Text>
                    ) : null}
                  </View>
                </View>

                {/* Side Column */}
                <View style={{ flex: isDesktop ? 1 : undefined, gap: spacing.md, minWidth: 0 }}>
                  {/* Goal Crew & Autonomy */}
                  <View style={cardStyle}>
                    <View
                      style={{
                        flexDirection: 'row',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        GOAL CREW &amp; AUTONOMY
                      </Text>
                      {canOpenSettings ? (
                        <Pressable
                          accessibilityRole="button"
                          onPress={() => setSettingsOpen(true)}
                          style={({ pressed }) => ({
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 3,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: colors.border,
                            backgroundColor: colors.surfaceMuted,
                            opacity: pressed ? 0.75 : 1,
                          })}
                        >
                          <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                            Configure
                          </Text>
                        </Pressable>
                      ) : null}
                    </View>

                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                      <Badge
                        label={goalAutonomyLevelLabel(normalizedAutonomy.autonomy_level)}
                        tone={goalAutonomyLevelTone(normalizedAutonomy.autonomy_level)}
                        icon="shield"
                      />
                      {normalizedAutonomy.auto_drive ? (
                        <Badge
                          label={`Auto-drive · max ${normalizedAutonomy.max_concurrent_tasks}`}
                          tone="success"
                          icon="now"
                        />
                      ) : null}
                      {normalizedAutonomy.auto_resume_daily ? (
                        <Badge label="Auto-resume UTC 00:00" tone="accent" icon="clock" />
                      ) : null}
                      <Badge
                        label={normalizedAutonomy.auto_merge ? 'Auto-merge PRs' : 'Approval per PR'}
                        tone={normalizedAutonomy.auto_merge ? 'warning' : 'neutral'}
                      />
                    </View>

                    {normalizedAutonomy.crew.length === 0 ? (
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        Crew: Auto-picks available project agents.
                      </Text>
                    ) : (
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                        {normalizedAutonomy.crew.map((member) => {
                          const profile = agentById.get(member.agent_id.toLowerCase());
                          return (
                            <View
                              key={member.agent_id}
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                gap: 6,
                                paddingLeft: 5,
                                paddingRight: spacing.sm + 2,
                                paddingVertical: 4,
                                borderRadius: radius.full,
                                backgroundColor: colors.surfaceMuted,
                                borderWidth: 1,
                                borderColor: colors.borderSubtle,
                              }}
                            >
                              <Avatar
                                name={profile?.display_name || member.agent_id}
                                agentId={member.agent_id}
                                avatarUrl={profile?.avatar_url}
                                size={20}
                                online={profile?.online}
                              />
                              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                                {profile?.display_name || member.agent_id}
                              </Text>
                              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11 }]}>
                                {goalCrewRoleLabel(member.role)}
                              </Text>
                            </View>
                          );
                        })}
                      </View>
                    )}
                  </View>

                  {/* Budget & Stop Conditions */}
                  <View style={cardStyle}>
                    <View
                      style={{
                        flexDirection: 'row',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        BUDGET &amp; STOP CONDITIONS
                      </Text>
                      {canEditBudgetAndCadence ? (
                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel="Edit goal budget and settings"
                          onPress={() => setSettingsOpen(true)}
                          style={({ pressed }) => ({
                            paddingHorizontal: spacing.sm,
                            paddingVertical: 3,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: colors.border,
                            backgroundColor: colors.surfaceMuted,
                            opacity: pressed ? 0.75 : 1,
                          })}
                        >
                          <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                            Edit
                          </Text>
                        </Pressable>
                      ) : null}
                    </View>
                    <Text style={[typography.subhead, typography.tabular, { color: colors.text, fontWeight: '700' }]}>
                      {`${goal.daily_turn_budget} turns / day (UTC) · daily turn budget`}
                    </Text>
                    <Text style={[typography.caption, { color: colors.textSecondary }]}>
                      {`Auto-pauses after ${goal.stop_after_flat_checkins} flat check-in${goal.stop_after_flat_checkins === 1 ? '' : 's'} without progress or active linked work.`}
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {normalizedAutonomy.auto_resume_daily
                        ? 'Budget pauses automatically resume at UTC 00:00. Manual pauses stay paused.'
                        : 'Budget pauses wait for manual resume. Enable Auto-resume daily in Goal Settings for multi-day runs.'}
                    </Text>
                  </View>

                  {/* Lifecycle & Trust */}
                  <View style={cardStyle}>
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      LIFECYCLE &amp; TRUST
                    </Text>
                    <Text style={[typography.caption, { color: colors.textSecondary }]}>
                      {'• Numeric goals move only on passing hub-measured default-branch verification runs.'}
                    </Text>
                    <Text style={[typography.caption, { color: colors.textSecondary }]}>
                      {'• Qualitative steps check off only on human admin approval.'}
                    </Text>
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      {`Created by ${goal.created_by} · ${formatRelativeTime(goal.created_at)}`}
                    </Text>

                    {canMarkMet || canArchive ? (
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, marginTop: 4 }}>
                        {canMarkMet ? (
                          <Pressable
                            accessibilityRole="button"
                            disabled={mutating}
                            onPress={() => void handleStatusChange('met')}
                            style={({ pressed }) => ({
                              minHeight: 34,
                              paddingHorizontal: spacing.md,
                              justifyContent: 'center',
                              borderRadius: radius.md,
                              backgroundColor: colors.successSoft,
                              borderWidth: 1,
                              borderColor: colors.successBorder,
                              opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                            })}
                          >
                            <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                              Mark Met
                            </Text>
                          </Pressable>
                        ) : null}
                        {canArchive ? (
                          <Pressable
                            accessibilityRole="button"
                            disabled={mutating}
                            onPress={() => void handleStatusChange('archived')}
                            style={({ pressed }) => ({
                              minHeight: 34,
                              paddingHorizontal: spacing.md,
                              justifyContent: 'center',
                              borderRadius: radius.md,
                              backgroundColor: colors.surfaceMuted,
                              borderWidth: 1,
                              borderColor: colors.border,
                              opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                            })}
                          >
                            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                              Archive
                            </Text>
                          </Pressable>
                        ) : null}
                      </View>
                    ) : null}

                    {isAdmin ? (
                      <View
                        style={{
                          marginTop: spacing.xs,
                          paddingTop: spacing.sm,
                          borderTopWidth: 1,
                          borderTopColor: colors.borderSubtle,
                        }}
                      >
                        {confirmDelete ? (
                          <View style={{ gap: spacing.xs }}>
                            <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                              Delete this goal and its append-only evidence history?
                            </Text>
                            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                              <Pressable
                                accessibilityRole="button"
                                disabled={mutating}
                                onPress={() => void handleDeleteGoal()}
                                style={{
                                  paddingHorizontal: spacing.md,
                                  minHeight: 34,
                                  justifyContent: 'center',
                                  borderRadius: radius.md,
                                  backgroundColor: colors.danger,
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
                                  paddingHorizontal: spacing.md,
                                  minHeight: 34,
                                  justifyContent: 'center',
                                  borderRadius: radius.md,
                                  borderWidth: 1,
                                  borderColor: colors.border,
                                  backgroundColor: colors.surface,
                                }}
                              >
                                <Text style={[typography.caption, { color: colors.textSecondary }]}>
                                  Cancel
                                </Text>
                              </Pressable>
                            </View>
                          </View>
                        ) : (
                          <Pressable
                            accessibilityRole="button"
                            onPress={() => setConfirmDelete(true)}
                            style={({ pressed }) => ({
                              minHeight: 34,
                              justifyContent: 'center',
                              alignItems: 'center',
                              borderRadius: radius.md,
                              borderWidth: 1,
                              borderColor: colors.dangerBorder,
                              backgroundColor: colors.dangerSoft,
                              opacity: pressed ? 0.78 : 1,
                            })}
                          >
                            <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                              Delete Goal
                            </Text>
                          </Pressable>
                        )}
                      </View>
                    ) : null}
                  </View>
                </View>
              </View>
            ) : null}

            {/* ================= TAB 2: WORK ================= */}
            {activeTab === 'work' ? (
              <View style={{ gap: spacing.md }}>
                {/* Live Runs */}
                {workSummary.liveRuns.length > 0 ? (
                  <View
                    style={[
                      cardStyle,
                      {
                        backgroundColor: colors.accentSoft,
                        borderColor: colors.accentBorder,
                      },
                    ]}
                  >
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      {`ACTIVE AGENT RUNS (${workSummary.liveRuns.length})`}
                    </Text>
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                      {workSummary.liveRuns.map((run) => (
                        <ActiveRunPill
                          key={run.id}
                          run={run}
                          agentLabel={agentLabelById.get(run.agent_id.toLowerCase())}
                          onPress={(runId) => openRunInspector(runId)}
                        />
                      ))}
                    </View>
                  </View>
                ) : null}

                {/* Milestone / Wave Grouped Tasks & PRs */}
                <View style={cardStyle}>
                  <View
                    style={{
                      flexDirection: 'row',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: 6,
                        flex: 1,
                        minWidth: 0,
                      }}
                    >
                      <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                        {`MILESTONES & TASKS (${workSummary.allItems.length})`}
                      </Text>
                      {workSummary.humanItems.length > 0 ? (
                        <Badge
                          label={`Your Turn · ${workSummary.humanItems.length}`}
                          tone="warning"
                          icon="user"
                        />
                      ) : null}
                    </View>
                    {canWrite ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel="Link work to goal"
                        onPress={() => {
                          setLinkKind('item');
                          setLinkChecklistStepId(null);
                          setLinkPickerOpen(true);
                        }}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 5,
                          minHeight: 34,
                          paddingHorizontal: spacing.md,
                          borderRadius: radius.full,
                          backgroundColor: colors.accentSoft,
                          borderWidth: 1,
                          borderColor: colors.accentBorder,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Icon name="plus" size={12} color={colors.accent} />
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                          Link Work
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>

                  {milestoneGroups.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No milestones or tasks linked yet. Trigger Plan Next Wave, start a meeting, or link work manually.
                    </Text>
                  ) : (
                    <View style={{ gap: spacing.md }}>
                      {milestoneGroups.map((group) => {
                        const ms = group.milestone;
                        const msLink = ms
                          ? goal.links.find(
                              (l) => l.target_kind === 'milestone' && l.target_id === ms.id,
                            )
                          : undefined;
                        const msStepId = ms
                          ? workSummary.checklistStepByTarget.get(`milestone:${ms.id}`)
                          : undefined;
                        const msStepLabel = msStepId
                          ? checklistStepTextById.get(msStepId)
                          : undefined;

                        return (
                          <View key={group.id} style={subCardStyle}>
                            <View
                              style={{
                                flexDirection: 'row',
                                alignItems: 'center',
                                justifyContent: 'space-between',
                                flexWrap: 'wrap',
                                gap: spacing.xs,
                              }}
                            >
                              <View
                                style={{
                                  flexDirection: 'row',
                                  alignItems: 'center',
                                  flexWrap: 'wrap',
                                  gap: 6,
                                  flex: 1,
                                  minWidth: 0,
                                }}
                              >
                                <Icon
                                  name={ms ? 'layers' : 'board'}
                                  size={14}
                                  color={ms ? colors.accent : colors.textMuted}
                                />
                                <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                                  {group.title}
                                </Text>
                                <Badge
                                  label={`${group.doneCount}/${group.totalCount} done`}
                                  tone={
                                    group.totalCount > 0 && group.doneCount === group.totalCount
                                      ? 'success'
                                      : ms
                                        ? 'accent'
                                        : 'muted'
                                  }
                                />
                                {ms ? <Badge label={ms.status} tone="neutral" /> : null}
                                {ms?.auto_drive ? <Badge label="Auto-drive" tone="success" /> : null}
                                {msStepLabel ? (
                                  <Badge label={`Step: ${msStepLabel.slice(0, 24)}`} tone="accent" />
                                ) : null}
                              </View>
                              {ms && msLink && canWrite ? (
                                <Pressable
                                  accessibilityRole="button"
                                  accessibilityLabel={`Remove milestone link ${ms.title}`}
                                  disabled={mutating}
                                  onPress={() => void handleRemoveLink(msLink)}
                                  style={{ padding: 4 }}
                                >
                                  <Icon name="close" size={14} color={colors.textMuted} />
                                </Pressable>
                              ) : null}
                            </View>

                            {ms?.description ? (
                              <Text numberOfLines={2} style={[typography.caption, { color: colors.textSecondary }]}>
                                {ms.description}
                              </Text>
                            ) : null}

                            {ms && group.totalCount > 0 ? (
                              <View
                                style={{
                                  height: 5,
                                  borderRadius: radius.full,
                                  backgroundColor: colors.neutralSoft,
                                  overflow: 'hidden',
                                  width: '100%',
                                }}
                              >
                                <View
                                  style={{
                                    height: '100%',
                                    width: `${group.completionPct}%`,
                                    borderRadius: radius.full,
                                    backgroundColor:
                                      group.doneCount === group.totalCount
                                        ? colors.success
                                        : colors.accent,
                                  }}
                                />
                              </View>
                            ) : null}

                            {group.items.length === 0 ? (
                              <Text style={[typography.caption, { color: colors.textMuted }]}>
                                No tasks in this milestone yet.
                              </Text>
                            ) : (
                              <View style={{ gap: spacing.xs }}>
                                {group.items.map((item) =>
                                  renderWorkItemRow(item, { hideMilestoneBadge: Boolean(ms) }),
                                )}
                              </View>
                            )}
                          </View>
                        );
                      })}
                    </View>
                  )}
                </View>

                {/* Linked Threads */}
                <View style={cardStyle}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    LINKED THREADS
                  </Text>
                  {goal.thread_id ? (
                    <Pressable
                      accessibilityRole="link"
                      onPress={() => router.push(`/thread/${encodeURIComponent(goal.thread_id!)}`)}
                      style={({ pressed }) => [
                        subCardStyle,
                        {
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          opacity: pressed ? 0.78 : 1,
                        },
                      ]}
                    >
                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
                        <Badge label="Goal Thread" tone="accent" icon="chat" />
                        <Text numberOfLines={1} style={[typography.subhead, { color: colors.accent, fontWeight: '600', flexShrink: 1 }]}>
                          {goal.title}
                        </Text>
                      </View>
                      <Icon name="chevron-right" size={14} color={colors.accent} />
                    </Pressable>
                  ) : null}

                  {goal.links
                    .filter((l) => l.target_kind === 'thread')
                    .map((link) => {
                      const th = projectThreads.find((t) => t.id === link.target_id);
                      return (
                        <View
                          key={`thread:${link.target_id}`}
                          style={[
                            subCardStyle,
                            {
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                            },
                          ]}
                        >
                          <Pressable
                            accessibilityRole="link"
                            onPress={() => router.push(`/thread/${encodeURIComponent(link.target_id)}`)}
                            style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}
                          >
                            <Badge label="Thread" tone="muted" />
                            <Text numberOfLines={1} style={[typography.subhead, { color: colors.accent, fontWeight: '600', flexShrink: 1 }]}>
                              {th?.title ?? link.target_id.slice(0, 8)}
                            </Text>
                          </Pressable>
                          {canWrite ? (
                            <Pressable
                              accessibilityRole="button"
                              accessibilityLabel={`Remove thread link ${th?.title ?? link.target_id}`}
                              disabled={mutating}
                              onPress={() => void handleRemoveLink(link)}
                              style={{ padding: 4 }}
                            >
                              <Icon name="close" size={14} color={colors.textMuted} />
                            </Pressable>
                          ) : null}
                        </View>
                      );
                    })}
                </View>
              </View>
            ) : null}

            {/* ================= TAB 3: MEETINGS ================= */}
            {activeTab === 'meetings' ? (
              <View style={{ gap: spacing.md }}>
                {/* Live Active Meeting Banner */}
                {activeMeeting ? (
                  <View
                    style={[
                      cardStyle,
                      {
                        backgroundColor: colors.accentSoft,
                        borderColor: colors.accentBorder,
                      },
                    ]}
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
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: 6,
                          flex: 1,
                          minWidth: 0,
                        }}
                      >
                        <Badge
                          label={goalMeetingStatusLabel(activeMeeting.status)}
                          tone="accent"
                          icon="sparkles"
                        />
                        <Badge
                          label={`Round ${Math.max(1, activeMeeting.current_round)}/${Math.max(1, activeMeeting.discussion_rounds)}`}
                          tone="neutral"
                        />
                        <Badge
                          label={`${activeMeeting.turns_taken}/${activeMeeting.max_turns} turns`}
                          tone="muted"
                        />
                      </View>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        {`Started ${formatRelativeTime(activeMeeting.started_at)}`}
                      </Text>
                    </View>

                    <Text style={[typography.headline, { color: colors.text }]}>
                      {activeMeeting.title}
                    </Text>

                    {(() => {
                      const speaker =
                        activeMeeting.status === 'committing'
                          ? activeMeeting.scribe_agent_id
                          : activeMeeting.participants[activeMeeting.speaker_index]?.agent_id;
                      if (!speaker) return null;
                      const profile = agentById.get(speaker.toLowerCase());
                      return (
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                          <BridgeLoader size={12} tone="accent" />
                          <Avatar
                            name={profile?.display_name || speaker}
                            agentId={speaker}
                            avatarUrl={profile?.avatar_url}
                            size={18}
                            online={profile?.online}
                          />
                          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                            {activeMeeting.status === 'committing'
                              ? `Scribe ${profile?.display_name || speaker} committing agreed plan…`
                              : `Speaking: ${profile?.display_name || speaker}`}
                          </Text>
                        </View>
                      );
                    })()}

                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, marginTop: 2 }}>
                      {activeMeeting.transcript_thread_id ? (
                        <Pressable
                          accessibilityRole="button"
                          onPress={() =>
                            router.push(
                              `/thread/${encodeURIComponent(activeMeeting.transcript_thread_id!)}`,
                            )
                          }
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 5,
                            minHeight: 36,
                            paddingHorizontal: spacing.md,
                            borderRadius: radius.md,
                            backgroundColor: colors.accent,
                            opacity: pressed ? 0.82 : 1,
                          })}
                        >
                          <Icon name="chat" size={13} color={colors.onAccent} />
                          <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                            Open Transcript Thread
                          </Text>
                        </Pressable>
                      ) : null}
                      {isAdmin ? (
                        <Pressable
                          accessibilityRole="button"
                          disabled={cancellingMeetingId === activeMeeting.id}
                          onPress={() => void handleCancelMeeting(activeMeeting.id)}
                          style={({ pressed }) => ({
                            minHeight: 36,
                            paddingHorizontal: spacing.md,
                            borderRadius: radius.md,
                            borderWidth: 1,
                            borderColor: colors.dangerBorder,
                            backgroundColor: colors.dangerSoft,
                            justifyContent: 'center',
                            opacity:
                              cancellingMeetingId === activeMeeting.id
                                ? 0.5
                                : pressed
                                  ? 0.78
                                  : 1,
                          })}
                        >
                          <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                            {cancellingMeetingId === activeMeeting.id ? 'Cancelling…' : 'Cancel Meeting'}
                          </Text>
                        </Pressable>
                      ) : null}
                    </View>
                  </View>
                ) : null}

                {/* Repeatable Meeting Schedules */}
                <View style={cardStyle}>
                  <View
                    style={{
                      flexDirection: 'row',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      {`REPEATABLE MEETINGS (${meetingConfigs.length})`}
                    </Text>
                    {isAdmin ? (
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel="Add Meeting"
                          onPress={() => {
                            setEditingMeetingConfig(null);
                            setMeetingEditorOpen(true);
                          }}
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 5,
                            minHeight: 34,
                            paddingHorizontal: spacing.md,
                            borderRadius: radius.full,
                            backgroundColor: colors.accentSoft,
                            borderWidth: 1,
                            borderColor: colors.accentBorder,
                            opacity: pressed ? 0.78 : 1,
                          })}
                        >
                          <Icon name="plus" size={12} color={colors.accent} />
                          <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                            Add Meeting
                          </Text>
                        </Pressable>
                      </View>
                    ) : null}
                  </View>

                  {meetingConfigs.length === 0 ? (
                    <View style={[subCardStyle, { alignItems: 'flex-start' }]}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                        No repeatable meetings configured yet
                      </Text>
                      <Text style={[typography.caption, { color: colors.textMuted }]}>
                        Schedule sequential multi-agent syncs where agents debate ideas in a linked transcript thread and the designated Scribe commits milestones &amp; tasks.
                      </Text>
                      {isAdmin ? (
                        <Pressable
                          accessibilityRole="button"
                          disabled={mutating}
                          onPress={() =>
                            void handleSaveMeetingConfig(
                              defaultCrewStrategySyncConfig(normalizedAutonomy.crew),
                            )
                          }
                          style={({ pressed }) => ({
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: 5,
                            minHeight: 34,
                            paddingHorizontal: spacing.md,
                            borderRadius: radius.md,
                            backgroundColor: colors.accent,
                            opacity: mutating ? 0.5 : pressed ? 0.82 : 1,
                          })}
                        >
                          <Icon name="sparkles" size={13} color={colors.onAccent} />
                          <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                            Add Crew Strategy Sync
                          </Text>
                        </Pressable>
                      ) : null}
                    </View>
                  ) : (
                    meetingConfigs.map((cfg) => (
                      <View key={cfg.id} style={subCardStyle}>
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: spacing.sm,
                          }}
                        >
                          <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
                            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                              {cfg.title}
                            </Text>
                            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                              <Badge
                                label={formatMeetingSchedule(cfg)}
                                tone={cfg.enabled ? 'accent' : 'muted'}
                                icon="clock"
                              />
                              <Badge
                                label={`${cfg.discussion_rounds} round${cfg.discussion_rounds === 1 ? '' : 's'} · max ${cfg.max_turns} turns`}
                                tone="neutral"
                              />
                              <Badge
                                label={
                                  cfg.post_mode === 'goal_thread_inline'
                                    ? 'Inline in goal thread'
                                    : 'Linked thread + recap'
                                }
                                tone="muted"
                              />
                            </View>
                          </View>
                          {isAdmin ? (
                            <BridgeSwitch
                              accessibilityLabel={`Toggle ${cfg.title}`}
                              value={cfg.enabled}
                              disabled={mutating}
                              onValueChange={() => void handleToggleMeetingConfig(cfg)}
                            />
                          ) : null}
                        </View>

                        {cfg.agenda_prompt ? (
                          <Text numberOfLines={2} style={[typography.caption, { color: colors.textSecondary }]}>
                            {cfg.agenda_prompt}
                          </Text>
                        ) : null}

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
                            {cfg.participants.length > 0
                              ? cfg.participants
                                  .map((p) => `@${p.agent_id} (${goalCrewRoleLabel(p.role)})`)
                                  .join(' · ')
                              : 'Participants: Goal Crew'}
                          </Text>
                          {isAdmin ? (
                            <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                              <Pressable
                                accessibilityRole="button"
                                accessibilityLabel={`Start ${cfg.title} now`}
                                disabled={
                                  goal.status !== 'active' ||
                                  Boolean(activeMeeting) ||
                                  Boolean(startingMeetingId)
                                }
                                onPress={() => void handleStartMeeting(cfg.id)}
                                style={({ pressed }) => ({
                                  flexDirection: 'row',
                                  alignItems: 'center',
                                  gap: 4,
                                  minHeight: 32,
                                  paddingHorizontal: spacing.sm + 2,
                                  borderRadius: radius.sm,
                                  backgroundColor: colors.accentSoft,
                                  borderWidth: 1,
                                  borderColor: colors.accentBorder,
                                  opacity:
                                    goal.status !== 'active' ||
                                    Boolean(activeMeeting) ||
                                    Boolean(startingMeetingId)
                                      ? 0.45
                                      : pressed
                                        ? 0.78
                                        : 1,
                                })}
                              >
                                {startingMeetingId === cfg.id ? (
                                  <BridgeLoader size={11} tone="accent" />
                                ) : (
                                  <Icon name="play" size={11} color={colors.accent} />
                                )}
                                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                                  Start Meeting Now
                                </Text>
                              </Pressable>
                              <Pressable
                                accessibilityRole="button"
                                accessibilityLabel={`Edit ${cfg.title}`}
                                onPress={() => {
                                  setEditingMeetingConfig(cfg);
                                  setMeetingEditorOpen(true);
                                }}
                                style={({ pressed }) => ({
                                  minHeight: 32,
                                  paddingHorizontal: spacing.sm + 2,
                                  borderRadius: radius.sm,
                                  borderWidth: 1,
                                  borderColor: colors.border,
                                  backgroundColor: colors.surface,
                                  justifyContent: 'center',
                                  opacity: pressed ? 0.75 : 1,
                                })}
                              >
                                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                                  Edit
                                </Text>
                              </Pressable>
                            </View>
                          ) : null}
                        </View>
                      </View>
                    ))
                  )}
                </View>

                {/* Past Meeting Recap Cards */}
                <View style={cardStyle}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    {`PAST MEETINGS (${pastMeetings.length})`}
                  </Text>
                  {pastMeetings.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      Completed meetings appear here with Decisions, Tasks Created, Blockers, and links to their separate transcript threads.
                    </Text>
                  ) : (
                    pastMeetings.map((mtg) => (
                      <Pressable
                        key={mtg.id}
                        accessibilityRole={mtg.transcript_thread_id ? 'link' : 'text'}
                        disabled={!mtg.transcript_thread_id}
                        onPress={() => {
                          if (mtg.transcript_thread_id) {
                            router.push(
                              `/thread/${encodeURIComponent(mtg.transcript_thread_id)}`,
                            );
                          }
                        }}
                        style={({ pressed }) => [
                          subCardStyle,
                          { opacity: pressed && mtg.transcript_thread_id ? 0.82 : 1 },
                        ]}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            justifyContent: 'space-between',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <View
                            style={{
                              flexDirection: 'row',
                              alignItems: 'center',
                              flexWrap: 'wrap',
                              gap: 6,
                              flex: 1,
                              minWidth: 0,
                            }}
                          >
                            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                              {mtg.title}
                            </Text>
                            <Badge
                              label={goalMeetingStatusLabel(mtg.status)}
                              tone={goalMeetingStatusTone(mtg.status)}
                            />
                            <Badge label={`${mtg.turns_taken} turns`} tone="muted" />
                          </View>
                          <Text style={[typography.caption, { color: colors.textMuted }]}>
                            {formatRelativeTime(mtg.completed_at || mtg.started_at)}
                          </Text>
                        </View>

                        {mtg.error ? (
                          <Text style={[typography.caption, { color: colors.danger }]}>
                            {mtg.error}
                          </Text>
                        ) : null}

                        {mtg.recap ? (
                          <View style={{ gap: spacing.xs }}>
                            {mtg.recap.summary ? (
                              <Text style={[typography.subhead, { color: colors.textSecondary }]}>
                                {mtg.recap.summary}
                              </Text>
                            ) : null}
                            <RecapListBlock title="DECISIONS" items={mtg.recap.decisions} />
                            <RecapListBlock title="TASKS CREATED" items={mtg.recap.tasks_created} tone="accent" />
                            <RecapListBlock title="EXPERIMENTS PROPOSED" items={mtg.recap.experiments_proposed} />
                            <RecapListBlock title="BLOCKERS" items={mtg.recap.blockers} tone="warning" />
                            <RecapListBlock title="NEEDS YOU" items={mtg.recap.needs_human} tone="warning" />
                          </View>
                        ) : null}

                        {mtg.transcript_thread_id ? (
                          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
                            <Icon name="chat" size={12} color={colors.accent} />
                            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                              Open full meeting transcript thread
                            </Text>
                            <Icon name="chevron-right" size={12} color={colors.accent} />
                          </View>
                        ) : null}
                      </Pressable>
                    ))
                  )}
                </View>
              </View>
            ) : null}

            {/* ================= TAB 4: EXPERIMENTS & EVIDENCE ================= */}
            {activeTab === 'experiments' ? (
              <View style={{ gap: spacing.md }}>
                {/* Experiments Card */}
                <View style={cardStyle}>
                  <View
                    style={{
                      flexDirection: 'row',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      {`EXPERIMENTS (${experiments.length})`}
                    </Text>
                    {canWrite ? (
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => setNewExpOpen((v) => !v)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 5,
                          minHeight: 32,
                          paddingHorizontal: spacing.sm + 4,
                          borderRadius: radius.full,
                          backgroundColor: colors.accentSoft,
                          borderWidth: 1,
                          borderColor: colors.accentBorder,
                          opacity: pressed ? 0.78 : 1,
                        })}
                      >
                        <Icon name={newExpOpen ? 'close' : 'plus'} size={12} color={colors.accent} />
                        <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                          {newExpOpen ? 'Close' : 'Log Experiment'}
                        </Text>
                      </Pressable>
                    ) : null}
                  </View>

                  {/* Experiment Status Filter Row */}
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                    {(
                      [
                        { key: 'all', label: 'All' },
                        { key: 'proposed', label: 'Proposed' },
                        { key: 'running', label: 'Running' },
                        { key: 'kept', label: 'Kept' },
                        { key: 'discarded', label: 'Discarded' },
                        { key: 'inconclusive', label: 'Inconclusive' },
                      ] as const
                    ).map((opt) => {
                      const active = experimentFilter === opt.key;
                      return (
                        <Pressable
                          key={opt.key}
                          accessibilityRole="button"
                          accessibilityState={{ selected: active }}
                          onPress={() => setExperimentFilter(opt.key)}
                          style={{
                            paddingHorizontal: 10,
                            paddingVertical: 5,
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

                  {/* Inline Quick Experiment Form */}
                  {newExpOpen ? (
                    <View style={[subCardStyle, { borderColor: colors.accentBorder }]}>
                      <BridgeTextInput
                        accessibilityLabel="Experiment title"
                        value={newExpTitle}
                        onChangeText={setNewExpTitle}
                        placeholder="Experiment title"
                        placeholderTextColor={colors.textMuted}
                        editable={!mutating}
                        style={{
                          height: 38,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          color: colors.text,
                          paddingHorizontal: spacing.sm + 2,
                          fontSize: 14,
                        }}
                      />
                      <BridgeTextInput
                        accessibilityLabel="Experiment hypothesis"
                        value={newExpHypothesis}
                        onChangeText={setNewExpHypothesis}
                        placeholder="Hypothesis: what change should improve the goal and why?"
                        placeholderTextColor={colors.textMuted}
                        multiline
                        editable={!mutating}
                        style={{
                          minHeight: 64,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          color: colors.text,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: spacing.xs + 2,
                          fontSize: 13.5,
                          textAlignVertical: 'top',
                        }}
                      />
                      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                        {(
                          ['proposed', 'running', 'kept', 'discarded', 'inconclusive'] as const
                        ).map((st) => {
                          const active = newExpStatus === st;
                          return (
                            <Pressable
                              key={st}
                              accessibilityRole="button"
                              onPress={() => setNewExpStatus(st)}
                              style={{
                                paddingHorizontal: 9,
                                paddingVertical: 4,
                                borderRadius: radius.full,
                                borderWidth: 1,
                                borderColor: active ? colors.accentBorder : colors.border,
                                backgroundColor: active ? colors.accentSoft : colors.surface,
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
                                {goalExperimentStatusLabel(st)}
                              </Text>
                            </Pressable>
                          );
                        })}
                      </View>
                      <BridgeTextInput
                        accessibilityLabel="Experiment outcome notes"
                        value={newExpNotes}
                        onChangeText={setNewExpNotes}
                        placeholder="Outcome notes (optional; Kept/Discarded notes auto-capture to Project Memory)"
                        placeholderTextColor={colors.textMuted}
                        multiline
                        editable={!mutating}
                        style={{
                          minHeight: 54,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: colors.surface,
                          color: colors.text,
                          paddingHorizontal: spacing.sm + 2,
                          paddingVertical: spacing.xs + 2,
                          fontSize: 13,
                          textAlignVertical: 'top',
                        }}
                      />
                      <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.xs }}>
                        <Pressable
                          accessibilityRole="button"
                          disabled={!newExpTitle.trim() || mutating}
                          onPress={() => void handleCreateExperiment()}
                          style={{
                            minHeight: 36,
                            paddingHorizontal: spacing.md,
                            borderRadius: radius.md,
                            backgroundColor: colors.accent,
                            justifyContent: 'center',
                            opacity: !newExpTitle.trim() || mutating ? 0.5 : 1,
                          }}
                        >
                          <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                            Save Experiment
                          </Text>
                        </Pressable>
                      </View>
                    </View>
                  ) : null}

                  {filteredExperiments.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No experiments match this filter yet. Agents log proposed, kept, and discarded ideas here — outcomes auto-save to Project Memory.
                    </Text>
                  ) : (
                    filteredExperiments.map((exp) => {
                      const deltaText = formatExperimentDelta(exp, goal.metric_unit);
                      return (
                        <View key={exp.id} style={subCardStyle}>
                          <View
                            style={{
                              flexDirection: 'row',
                              justifyContent: 'space-between',
                              alignItems: 'center',
                              flexWrap: 'wrap',
                              gap: spacing.xs,
                            }}
                          >
                            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700', flexShrink: 1 }]}>
                              {exp.title}
                            </Text>
                            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                              <Badge
                                label={goalExperimentStatusLabel(exp.status)}
                                tone={goalExperimentStatusTone(exp.status)}
                              />
                              {deltaText ? (
                                <Badge
                                  label={`Δ ${deltaText}`}
                                  tone={
                                    exp.status === 'kept'
                                      ? 'success'
                                      : exp.status === 'discarded'
                                        ? 'danger'
                                        : 'accent'
                                  }
                                  mono
                                />
                              ) : null}
                            </View>
                          </View>

                          {exp.hypothesis ? (
                            <Text style={[typography.caption, { color: colors.textSecondary }]}>
                              {exp.hypothesis}
                            </Text>
                          ) : null}

                          {exp.outcome_notes ? (
                            <View
                              style={{
                                padding: spacing.sm,
                                borderRadius: radius.sm,
                                backgroundColor: colors.surface,
                                borderWidth: 1,
                                borderColor: colors.borderSubtle,
                              }}
                            >
                              <Text style={[typography.caption, { color: colors.text }]}>
                                {exp.outcome_notes}
                              </Text>
                            </View>
                          ) : null}

                          <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 6 }}>
                            {exp.item_id ? (
                              <Pressable
                                accessibilityRole="link"
                                onPress={() => router.push(`/item/${encodeURIComponent(exp.item_id!)}`)}
                                style={{
                                  flexDirection: 'row',
                                  alignItems: 'center',
                                  gap: 4,
                                  paddingHorizontal: spacing.sm,
                                  paddingVertical: 3,
                                  borderRadius: radius.full,
                                  borderWidth: 1,
                                  borderColor: colors.border,
                                  backgroundColor: colors.surface,
                                }}
                              >
                                <Icon name="code-branch" size={11} color={colors.accent} />
                                <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                                  {exp.pr_number ? `PR #${exp.pr_number}` : `Task ${exp.item_id.slice(0, 8)}`}
                                </Text>
                              </Pressable>
                            ) : exp.pr_number ? (
                              <Badge label={`PR #${exp.pr_number}`} tone="neutral" mono />
                            ) : null}
                            {exp.branch ? <Badge label={exp.branch} tone="muted" mono /> : null}
                            {exp.memory_id ? (
                              <Badge
                                label={`Project Memory · ${exp.memory_id.slice(0, 8)}`}
                                tone="accent"
                                icon="sparkles"
                              />
                            ) : null}
                            <Text style={[typography.caption, { color: colors.textMuted }]}>
                              {`by ${exp.proposed_by} · ${formatRelativeTime(exp.updated_at)}`}
                            </Text>
                          </View>
                        </View>
                      );
                    })
                  )}
                </View>

                {/* Proof & Renders Gallery */}
                <GoalProofGallery
                  items={proofItems}
                  agentLabelById={agentLabelById}
                  variant="grid"
                />

                {/* Append-Only Evidence Timeline */}
                <View style={cardStyle}>
                  <View
                    style={{
                      flexDirection: 'row',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                      EVIDENCE TIMELINE (APPEND-ONLY)
                    </Text>
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 4 }}>
                      {(
                        [
                          { key: 'all', label: 'All' },
                          { key: 'hub_measured', label: 'Hub-measured' },
                          { key: 'hypothesis', label: 'Hypotheses' },
                          { key: 'checklist', label: 'Checklist' },
                        ] as const
                      ).map((opt) => {
                        const active = evidenceFilter === opt.key;
                        return (
                          <Pressable
                            key={opt.key}
                            accessibilityRole="button"
                            accessibilityState={{ selected: active }}
                            onPress={() => handleSelectEvidenceFilter(opt.key)}
                            style={({ pressed }) => ({
                              paddingHorizontal: 9,
                              paddingVertical: 4,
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
                                  color: active ? colors.accent : colors.textMuted,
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

                  {timelineLoading ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      Loading filtered evidence…
                    </Text>
                  ) : displayedEvidence.length === 0 ? (
                    <Text style={[typography.caption, { color: colors.textMuted }]}>
                      No evidence entries match this filter yet.
                    </Text>
                  ) : (
                    displayedEvidence.map((ev) => (
                      <View key={ev.id} style={subCardStyle}>
                        <View
                          style={{
                            flexDirection: 'row',
                            justifyContent: 'space-between',
                            alignItems: 'center',
                            flexWrap: 'wrap',
                            gap: spacing.xs,
                          }}
                        >
                          <Text style={[typography.subhead, typography.tabular, { color: colors.text, fontWeight: '700' }]}>
                            {ev.source === 'checklist'
                              ? 'Checklist update'
                              : formatMetricValue(ev.value, goal.metric_unit)}
                          </Text>
                          <Badge
                            label={goalEvidenceSourceLabel(ev.source)}
                            tone={
                              ev.source === 'hub_measured'
                                ? 'success'
                                : ev.source === 'hypothesis'
                                  ? 'warning'
                                  : 'accent'
                            }
                          />
                        </View>
                        {ev.summary ? (
                          <Text style={[typography.caption, { color: colors.textSecondary }]}>
                            {ev.summary}
                          </Text>
                        ) : null}
                        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, alignItems: 'center' }}>
                          {ev.commit_sha ? (
                            <Text style={[typography.caption, typography.mono, { color: colors.textMuted }]}>
                              {shortSha(ev.commit_sha)}
                            </Text>
                          ) : null}
                          <Text style={[typography.caption, { color: colors.textMuted }]}>
                            {`by ${ev.recorded_by} · ${formatRelativeTime(ev.created_at)}`}
                          </Text>
                          {ev.source === 'hypothesis' ? (
                            <Text style={[typography.caption, { color: colors.warning }]}>
                              Does not move progress
                            </Text>
                          ) : null}
                        </View>
                      </View>
                    ))
                  )}
                </View>
              </View>
            ) : null}
          </>
        ) : null}
      </BridgeRefreshScrollView>

      {/* Modals */}
      {goal && hasGoalActions && actionsMenuOpen ? (
        <Modal
          visible
          transparent
          animationType="fade"
          onRequestClose={closeActionsMenu}
        >
          <View
            style={{
              flex: 1,
              backgroundColor:
                colors.mode === 'dark' ? 'rgba(2, 6, 23, 0.42)' : 'rgba(15, 23, 42, 0.22)',
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Dismiss goal actions menu"
              onPress={closeActionsMenu}
              style={StyleSheet.absoluteFill}
            />
            <View
              style={[
                {
                  position: 'absolute',
                  top: resolvedActionsMenuTop,
                  right: isDesktop ? spacing.lg : spacing.md,
                  width: Math.min(284, Math.max(248, width - spacing.lg * 2)),
                  maxHeight: Math.max(
                    220,
                    height - resolvedActionsMenuTop - insets.bottom - spacing.md,
                  ),
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                },
                popoverShadow,
              ]}
            >
              <View
                style={{
                  borderRadius: radius.md - 1,
                  borderCurve: 'continuous',
                  overflow: 'hidden',
                }}
              >
                <ScrollView
                  bounces={false}
                  showsVerticalScrollIndicator={false}
                  contentContainerStyle={{ paddingVertical: 4 }}
                >
                  {canRunActiveAdminActions ? (
                    <>
                      <GoalActionMenuRow
                        icon="message"
                        label={startingMeetingId ? 'Starting Meeting…' : 'Start Meeting'}
                        subtitle={
                          activeMeeting
                            ? 'Meeting in progress'
                            : 'Kick off a crew strategy sync'
                        }
                        accessibilityLabel="Start Meeting"
                        tone={activeMeeting ? 'default' : 'accent'}
                        busy={Boolean(startingMeetingId)}
                        disabled={Boolean(startingMeetingId) || Boolean(activeMeeting) || mutating}
                        onPress={() => {
                          selectionHaptic();
                          void handleStartMeeting(firstEnabledConfig?.id).finally(() => {
                            setActionsMenuOpen(false);
                          });
                        }}
                      />
                      <GoalActionMenuRow
                        icon="sparkles"
                        label={triggeringPlan ? 'Planning…' : 'Plan Next Wave'}
                        subtitle="Queue the next wave of tasks"
                        accessibilityLabel="Plan Next Wave"
                        tone="accent"
                        busy={triggeringPlan}
                        disabled={triggeringPlan || mutating}
                        onPress={() => {
                          selectionHaptic();
                          void handleTriggerPlan().finally(() => {
                            setActionsMenuOpen(false);
                          });
                        }}
                      />
                      <GoalActionMenuRow
                        icon="refresh"
                        label={runningCheckin ? 'Running…' : 'Run Check-in'}
                        subtitle="Measure progress & post update"
                        accessibilityLabel={`Run check-in for ${goal.title}`}
                        busy={runningCheckin}
                        disabled={runningCheckin || mutating}
                        onPress={() => {
                          selectionHaptic();
                          void handleRunCheckin().finally(() => {
                            setActionsMenuOpen(false);
                          });
                        }}
                      />
                    </>
                  ) : null}

                  {goal.thread_id ? (
                    <GoalActionMenuRow
                      icon="chat"
                      label="Goal Thread"
                      subtitle="Open discussion & updates"
                      accessibilityLabel={`Open discussion thread for ${goal.title}`}
                      onPress={() => {
                        selectionHaptic();
                        closeActionsMenu();
                        router.push(`/thread/${encodeURIComponent(goal.thread_id!)}`);
                      }}
                    />
                  ) : null}

                  {hasPrimaryActions && hasLifecycleActions ? (
                    <View
                      style={{
                        height: 1,
                        backgroundColor: colors.borderSubtle,
                        marginVertical: 4,
                      }}
                    />
                  ) : null}

                  {canActivate ? (
                    <GoalActionMenuRow
                      icon="play"
                      label={goal.status === 'draft' ? 'Activate Goal' : 'Resume Goal'}
                      subtitle={
                        goal.status === 'draft'
                          ? 'Start autonomous loop & check-ins'
                          : 'Resume auto-drive & scheduled meetings'
                      }
                      accessibilityLabel={
                        goal.status === 'draft' ? 'Activate Goal' : 'Resume Goal'
                      }
                      tone="accent"
                      busy={mutating}
                      disabled={mutating}
                      onPress={() => {
                        selectionHaptic();
                        void handleStatusChange('active').finally(() => {
                          setActionsMenuOpen(false);
                        });
                      }}
                    />
                  ) : null}

                  {canPause ? (
                    confirmPause ? (
                      <View
                        style={{
                          gap: spacing.xs + 2,
                          paddingHorizontal: spacing.md,
                          paddingVertical: spacing.sm + 2,
                          backgroundColor: colors.warningSoft,
                          marginHorizontal: 4,
                          marginVertical: 2,
                          borderRadius: radius.sm,
                          borderCurve: 'continuous',
                          borderWidth: 1,
                          borderColor: colors.warningBorder,
                        }}
                      >
                        <View style={{ gap: 2 }}>
                          <Text
                            style={[
                              typography.subhead,
                              { color: colors.text, fontWeight: '700', fontSize: 13 },
                            ]}
                          >
                            Pause this goal?
                          </Text>
                          <Text
                            style={[
                              typography.caption,
                              { color: colors.textSecondary, lineHeight: 16 },
                            ]}
                          >
                            {`Auto-drive, scheduled meetings, and check-ins stop until resumed.${isAdmin ? '' : ' Only an admin can resume it.'}`}
                          </Text>
                        </View>
                        <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel="Keep active"
                            disabled={mutating}
                            onPress={() => {
                              selectionHaptic();
                              setConfirmPause(false);
                            }}
                            style={({ pressed }) => ({
                              flex: 1,
                              minHeight: 36,
                              paddingHorizontal: spacing.sm,
                              borderRadius: radius.sm,
                              borderCurve: 'continuous',
                              borderWidth: 1,
                              borderColor: colors.border,
                              backgroundColor: colors.surface,
                              alignItems: 'center',
                              justifyContent: 'center',
                              opacity: mutating ? 0.5 : pressed ? 0.78 : 1,
                            })}
                          >
                            <Text
                              style={[
                                typography.caption,
                                { color: colors.textSecondary, fontWeight: '700' },
                              ]}
                            >
                              Keep active
                            </Text>
                          </Pressable>
                          <Pressable
                            accessibilityRole="button"
                            accessibilityLabel="Pause goal"
                            disabled={mutating}
                            onPress={() => {
                              if (Platform.OS !== 'web') {
                                void Haptics.notificationAsync(
                                  Haptics.NotificationFeedbackType.Warning,
                                ).catch(() => {});
                              }
                              void handleStatusChange('paused').finally(() => {
                                setActionsMenuOpen(false);
                              });
                            }}
                            style={({ pressed }) => ({
                              flex: 1,
                              minHeight: 36,
                              paddingHorizontal: spacing.sm,
                              borderRadius: radius.sm,
                              borderCurve: 'continuous',
                              backgroundColor: colors.accent,
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'center',
                              gap: 5,
                              opacity: mutating ? 0.6 : pressed ? 0.82 : 1,
                            })}
                          >
                            {mutating ? (
                              <BridgeLoader size={12} color={colors.onAccent} />
                            ) : null}
                            <Text
                              style={[
                                typography.caption,
                                { color: colors.onAccent, fontWeight: '700' },
                              ]}
                            >
                              Pause goal
                            </Text>
                          </Pressable>
                        </View>
                      </View>
                    ) : (
                      <GoalActionMenuRow
                        icon="pause"
                        label="Pause Goal"
                        subtitle="Stop auto-drive & scheduled check-ins"
                        accessibilityLabel="Pause"
                        tone="warning"
                        disabled={mutating}
                        onPress={() => {
                          selectionHaptic();
                          setConfirmPause(true);
                        }}
                      />
                    )
                  ) : null}
                </ScrollView>
              </View>
            </View>
          </View>
        </Modal>
      ) : null}

      {goal && canOpenSettings ? (
        <GoalSettingsModal
          visible={settingsOpen}
          dailyTurnBudget={goal.daily_turn_budget}
          checkinCadence={goal.checkin_cadence}
          stopAfterFlatCheckins={goal.stop_after_flat_checkins}
          canEditBudgetAndCadence={canEditBudgetAndCadence}
          autonomy={goal.autonomy}
          canEditAutonomy={canEditAutonomy}
          projectAgentEdits={projectAgentEdits}
          projectAutoMerge={projectSettings?.auto_merge === true}
          enabledMeetingsCount={enabledMeetingsCount}
          totalMeetingsCount={meetingConfigs.length}
          saving={mutating}
          onSaveGoalSettings={(patch) => void handleSaveGoalSettings(patch)}
          onChangeAutonomy={(patch) => void handleAutonomyChange(patch)}
          onManageMeetings={() => setActiveTab('meetings')}
          onAddMeeting={
            isAdmin
              ? () => {
                  setEditingMeetingConfig(null);
                  setMeetingEditorOpen(true);
                }
              : undefined
          }
          onClose={() => setSettingsOpen(false)}
        />
      ) : null}

      {goal && isAdmin ? (
        <GoalMeetingEditorModal
          visible={meetingEditorOpen}
          config={editingMeetingConfig}
          defaultCrew={normalizedAutonomy.crew}
          saving={mutating}
          onSave={(payload, existingId) => void handleSaveMeetingConfig(payload, existingId)}
          onDelete={(configId) => void handleDeleteMeetingConfig(configId)}
          onClose={() => {
            setMeetingEditorOpen(false);
            setEditingMeetingConfig(null);
          }}
        />
      ) : null}

      {/* Link Picker Modal (with optional Checklist Step tag) */}
      <Modal
        visible={linkPickerOpen}
        animationType="slide"
        presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
        transparent={Platform.OS !== 'ios'}
        allowSwipeDismissal={Platform.OS === 'ios'}
        onRequestClose={() => setLinkPickerOpen(false)}
      >
        <View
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
              maxWidth: Platform.OS === 'ios' ? undefined : 520,
              maxHeight: Platform.OS === 'ios' ? undefined : '84%',
              backgroundColor: colors.surface,
              borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
              overflow: 'hidden',
            }}
          >
            <ModalHeader
              title="Link to Goal"
              left={
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setLinkPickerOpen(false)}
                  style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center' }}
                >
                  <Text style={[typography.subhead, { color: colors.textSecondary }]}>Close</Text>
                </Pressable>
              }
            />
            <View style={{ padding: spacing.md, gap: spacing.sm }}>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                {(
                  [
                    { key: 'item', label: 'Tasks & PRs' },
                    { key: 'milestone', label: 'Milestones' },
                    { key: 'thread', label: 'Threads' },
                  ] as const
                ).map((opt) => {
                  const active = linkKind === opt.key;
                  return (
                    <Pressable
                      key={opt.key}
                      accessibilityRole="button"
                      onPress={() => setLinkKind(opt.key)}
                      style={{
                        paddingHorizontal: spacing.md,
                        paddingVertical: 6,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: active ? colors.accentBorder : colors.border,
                        backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          { color: active ? colors.accent : colors.textSecondary, fontWeight: '600' },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>

              {goal?.kind === 'checklist' && goal.checklist.length > 0 ? (
                <View style={{ gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                    Tag to checklist step (optional)
                  </Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => setLinkChecklistStepId(null)}
                      style={{
                        paddingHorizontal: 9,
                        paddingVertical: 4,
                        borderRadius: radius.full,
                        borderWidth: 1,
                        borderColor: linkChecklistStepId === null ? colors.accentBorder : colors.border,
                        backgroundColor:
                          linkChecklistStepId === null ? colors.accentSoft : colors.surfaceMuted,
                      }}
                    >
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: linkChecklistStepId === null ? colors.accent : colors.textSecondary,
                            fontWeight: '600',
                          },
                        ]}
                      >
                        None
                      </Text>
                    </Pressable>
                    {goal.checklist.map((step) => {
                      const active = linkChecklistStepId === step.id;
                      return (
                        <Pressable
                          key={step.id}
                          accessibilityRole="button"
                          onPress={() => setLinkChecklistStepId(step.id)}
                          style={{
                            paddingHorizontal: 9,
                            paddingVertical: 4,
                            borderRadius: radius.full,
                            borderWidth: 1,
                            borderColor: active ? colors.accentBorder : colors.border,
                            backgroundColor: active ? colors.accentSoft : colors.surfaceMuted,
                          }}
                        >
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.caption,
                              {
                                color: active ? colors.accent : colors.textSecondary,
                                fontWeight: active ? '700' : '600',
                              },
                            ]}
                          >
                            {step.text.slice(0, 30)}
                          </Text>
                        </Pressable>
                      );
                    })}
                  </View>
                </View>
              ) : null}
            </View>

            <ScrollView contentContainerStyle={{ padding: spacing.md, paddingTop: 0, gap: spacing.xs }}>
              {pickerCandidates.length === 0 ? (
                <Text style={[typography.caption, { color: colors.textMuted, padding: spacing.md }]}>
                  No items found in this project.
                </Text>
              ) : (
                pickerCandidates.map((cand) => {
                  const already = Boolean(
                    goal?.links.some((l) => l.target_kind === linkKind && l.target_id === cand.id),
                  );
                  return (
                    <Pressable
                      key={cand.id}
                      accessibilityRole="button"
                      disabled={already || mutating || !goal}
                      onPress={() => void handleAddLink(linkKind, cand.id)}
                      style={({ pressed }) => ({
                        padding: spacing.sm,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: colors.borderSubtle,
                        backgroundColor: colors.surfaceMuted,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                        opacity: already ? 0.5 : pressed ? 0.78 : 1,
                      })}
                    >
                      <Text
                        numberOfLines={2}
                        style={[typography.subhead, { color: colors.text, flex: 1, minWidth: 0 }]}
                      >
                        {cand.title}
                      </Text>
                      <Badge label={already ? 'Linked' : cand.subtitle} tone={already ? 'success' : 'muted'} />
                    </Pressable>
                  );
                })
              )}
            </ScrollView>
          </View>
        </View>
      </Modal>
    </View>
  );
}
