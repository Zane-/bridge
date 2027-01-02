import * as Clipboard from 'expo-clipboard';
import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Modal, Pressable, Text, useWindowDimensions, View } from 'react-native';

import { Badge } from '@/components/badge';
import {
  BridgeFilterActiveTags,
  BridgeFilterDropdown,
  type BridgeFilterSection,
} from '@/components/bridge-filter-dropdown';
import { BridgeTextInput } from '@/components/bridge-text-input';
import {
  FLOW_BLOCK_FILTER_TABS,
  FlowAddBlockModal,
  FlowBlockLibrary,
  type FlowBlockFilterKey,
} from '@/components/flows/flow-block-library';
import { FlowBuilderView } from '@/components/flows/flow-builder-view';
import { FlowCopilotPanel } from '@/components/flows/flow-copilot-panel';
import {
  FlowCrystallizeModal,
  FlowCustomBlockModal,
} from '@/components/flows/flow-custom-block-modal';
import { FlowFixturesPanel } from '@/components/flows/flow-fixtures-panel';
import {
  FlowPackModal,
  type FlowPackModalMode,
} from '@/components/flows/flow-pack-modal';
import { FlowReplayInspector } from '@/components/flows/flow-replay-inspector';
import { FlowRunDiffView } from '@/components/flows/flow-run-diff-view';
import { FlowRunsView } from '@/components/flows/flow-runs-view';
import { FlowsListView } from '@/components/flows/flows-list-view';
import { Icon } from '@/components/icon';
import { buildFlowShortcutUrl, syncFlowsToAppIntents } from '@/lib/flow-intents';
import type { FlowCopilotDrawerDetent } from '@/lib/flows-helpers';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Message } from '@/types/bridge';
import type {
  CrystallizeReadiness,
  FlowBlockDefinition,
  FlowBlockKind,
  FlowDraft,
  FlowFixtureSuiteResult,
  FlowLastTriggerEvent,
  FlowLimits,
  FlowListFilter,
  FlowPack,
  FlowPatchOp,
  FlowRecord,
  FlowRunDetail,
  FlowRunDiff,
  FlowRunSummary,
  FlowSpec,
  FlowStepEvent,
  FlowStepSpec,
  FlowTestFixture,
} from '@/types/flows';

type FlowsSubTab = 'flows' | 'runs' | 'blocks';
type FlowsScreenMode = 'home' | 'builder' | 'replay' | 'diff';
type RunsFilterKey = 'all' | 'failed' | 'waiting_approval' | 'dry_run' | 'succeeded';

export interface FlowsScreenProps {
  initialFlowId?: string;
  initialRunId?: string;
  autoRun?: boolean;
  autoDryRun?: boolean;
  initialProjectSlug?: string;
  initialRunInputs?: Record<string, unknown>;
  launchSource?: string;
  deepLinkNonce?: number;
}

interface InsertTarget {
  index?: number;
  parentStepId?: string;
  laneKey?: string;
}

function buildStepFromBlock(block: FlowBlockDefinition): FlowStepSpec {
  const defaults: Record<string, unknown> = {};
  for (const [k, field] of Object.entries(block.inputs ?? {})) {
    if (field.default !== undefined && field.default !== null) {
      defaults[k] = field.default;
    } else if (field.type === 'boolean') {
      defaults[k] = false;
    } else {
      defaults[k] = '';
    }
  }
  const suffix = Math.floor(10 + Math.random() * 89);
  const baseId = (block.id.split('.').pop() || 'step').replace(/[^a-z0-9_]/gi, '_');
  const step: FlowStepSpec = {
    id: `${baseId}_${suffix}`,
    name: block.name,
    use: block.id,
    with: defaults,
  };
  if (block.id === 'logic.if_else') {
    step.branches = { then: [], else: [] };
  } else if (block.id === 'logic.switch') {
    step.cases = { case_1: [] };
    step.default = [];
  } else if (block.id === 'logic.parallel') {
    step.branches = { branch_a: [], branch_b: [] };
  } else if (block.id === 'logic.for_each') {
    step.body = [];
  } else if (block.id === 'logic.try_catch') {
    step.try = [];
    step.catch = [];
  }
  return step;
}

function insertStepIntoSpec(
  spec: FlowSpec,
  newStep: FlowStepSpec,
  target: InsertTarget,
): FlowSpec {
  const next: FlowSpec = JSON.parse(JSON.stringify(spec)) as FlowSpec;
  if (target.parentStepId && target.laneKey) {
    const parentStepId = target.parentStepId;
    const laneKey = target.laneKey;
    const attach = (steps: FlowStepSpec[]): boolean => {
      for (const s of steps) {
        if (s.id === parentStepId) {
          if (laneKey === 'default') {
            s.default = [...(s.default ?? []), newStep];
          } else if (laneKey === 'body') {
            s.body = [...(s.body ?? []), newStep];
          } else if (laneKey === 'try') {
            s.try = [...(s.try ?? []), newStep];
          } else if (laneKey === 'catch') {
            s.catch = [...(s.catch ?? []), newStep];
          } else if (laneKey === 'finally') {
            s.finally = [...(s.finally ?? []), newStep];
          } else if (s.cases && laneKey in s.cases) {
            s.cases[laneKey] = [...(s.cases[laneKey] ?? []), newStep];
          } else {
            s.branches = s.branches ?? {};
            s.branches[laneKey] = [...(s.branches[laneKey] ?? []), newStep];
          }
          return true;
        }
        if (s.branches) {
          for (const lane of Object.values(s.branches)) {
            if (attach(lane)) return true;
          }
        }
        if (s.cases) {
          for (const lane of Object.values(s.cases)) {
            if (attach(lane)) return true;
          }
        }
        if (s.default && attach(s.default)) return true;
        if (s.body && attach(s.body)) return true;
        if (s.try && attach(s.try)) return true;
        if (s.catch && attach(s.catch)) return true;
        if (s.finally && attach(s.finally)) return true;
      }
      return false;
    };
    if (attach(next.steps)) return next;
  }
  const idx =
    target.index !== undefined && target.index >= 0 && target.index <= next.steps.length
      ? target.index
      : next.steps.length;
  next.steps.splice(idx, 0, newStep);
  return next;
}

export function FlowsScreen({
  initialFlowId,
  initialRunId,
  autoRun = false,
  autoDryRun = false,
  initialProjectSlug,
  initialRunInputs,
  launchSource,
  deepLinkNonce = 0,
}: FlowsScreenProps = {}) {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const {
    api,
    flowsApi,
    activeProjectSlug,
    selectProject,
    agents,
    messages: storeMessages,
    flowsRevision,
    lastFlowLiveEvent,
    bumpFlowsRevision,
    refreshFlowRuns,
    showToast,
  } = useBridgeStore();

  const [subTab, setSubTab] = useState<FlowsSubTab>('flows');
  const [screenMode, setScreenMode] = useState<FlowsScreenMode>('home');
  const [listFilter, setListFilter] = useState<FlowListFilter>('all');
  const [flowsSearch, setFlowsSearch] = useState('');
  const [runsFilter, setRunsFilter] = useState<RunsFilterKey>('all');
  const [runsSearch, setRunsSearch] = useState('');
  const [blocksSearch, setBlocksSearch] = useState('');
  const [blocksCategory, setBlocksCategory] = useState<FlowBlockFilterKey>('all');
  const [confirmDeleteOpen, setConfirmDeleteOpen] = useState(false);
  const [deletingFlow, setDeletingFlow] = useState(false);

  const [flows, setFlows] = useState<FlowRecord[]>([]);
  const [blocks, setBlocks] = useState<FlowBlockDefinition[]>([]);
  const [drafts, setDrafts] = useState<FlowDraft[]>([]);
  const [runs, setRuns] = useState<FlowRunSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [busyFlowId, setBusyFlowId] = useState<string | null>(null);
  const [builderBusy, setBuilderBusy] = useState(false);

  // Builder state
  const [activeFlowRecord, setActiveFlowRecord] = useState<FlowRecord | null>(null);
  const [editingSpec, setEditingSpec] = useState<FlowSpec | null>(null);
  const [activeDraft, setActiveDraft] = useState<FlowDraft | null>(null);
  const [draftMessages, setDraftMessages] = useState<Message[]>([]);
  const [copilotOpen, setCopilotOpen] = useState(false);
  const [copilotSnapRequest, setCopilotSnapRequest] = useState<{
    detent: FlowCopilotDrawerDetent;
    nonce: number;
  } | null>(null);
  const [copilotBusy, setCopilotBusy] = useState(false);
  const [lastRealEvent, setLastRealEvent] = useState<FlowLastTriggerEvent | null>(null);

  const requestCopilotDetent = useCallback((detent: FlowCopilotDrawerDetent) => {
    setCopilotOpen(detent !== 'collapsed');
    setCopilotSnapRequest((prev) => ({
      detent,
      nonce: (prev?.nonce ?? 0) + 1,
    }));
  }, []);

  const handleCopilotDetentChange = useCallback((detent: FlowCopilotDrawerDetent) => {
    setCopilotOpen(detent !== 'collapsed');
  }, []);

  const handleCopilotClose = useCallback(() => {
    setCopilotOpen(false);
  }, []);

  // Replay, Diff & Nested Sub-Flow state
  const [replayDetail, setReplayDetail] = useState<FlowRunDetail | null>(null);
  const [replayBreadcrumbs, setReplayBreadcrumbs] = useState<
    { runId: string; label: string }[]
  >([]);
  const [replayBusy, setReplayBusy] = useState(false);
  const [debuggingRunId, setDebuggingRunId] = useState<string | null>(null);
  const [pinningFixture, setPinningFixture] = useState(false);

  // Wave 1 Feature #1: Live canvas execution glow + streaming events
  const [liveRun, setLiveRun] = useState<FlowRunSummary | null>(null);
  const [liveEvents, setLiveEvents] = useState<FlowStepEvent[]>([]);

  // Wave 1 Feature #4: Run-to-Run Diff & Pinned Test Fixtures
  const [diffDetail, setDiffDetail] = useState<FlowRunDiff | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [fixturesOpen, setFixturesOpen] = useState(false);
  const [fixtures, setFixtures] = useState<FlowTestFixture[]>([]);
  const [fixturesLoading, setFixturesLoading] = useState(false);
  const [fixtureSuiteResult, setFixtureSuiteResult] = useState<FlowFixtureSuiteResult | null>(null);
  const [runningFixtures, setRunningFixtures] = useState(false);
  const [deletingFixtureId, setDeletingFixtureId] = useState<string | null>(null);

  // Modals (#3 Crystallize, #8 Flow Pack, Add Block, Custom Block)
  const [addBlockTarget, setAddBlockTarget] = useState<InsertTarget | null>(null);
  const [customBlockModal, setCustomBlockModal] = useState<{
    visible: boolean;
    editingBlock: FlowBlockDefinition | null;
  }>({ visible: false, editingBlock: null });
  const [crystallizeModal, setCrystallizeModal] = useState<{
    visible: boolean;
    block: FlowBlockDefinition | null;
    readiness: CrystallizeReadiness | null;
    loading: boolean;
  }>({ visible: false, block: null, readiness: null, loading: false });
  const [packModal, setPackModal] = useState<{
    visible: boolean;
    mode: FlowPackModalMode;
    pack: FlowPack | null;
    loading: boolean;
  }>({ visible: false, mode: 'import', pack: null, loading: false });

  const handledDeepLinkKeyRef = useRef<string | null>(null);

  const projectSlug = activeProjectSlug || '';
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;
  const loadSeqRef = useRef(0);
  const flowsCountRef = useRef(0);
  flowsCountRef.current = flows.length;
  const activeDraftIdRef = useRef<string | null>(null);
  activeDraftIdRef.current = activeDraft?.id ?? null;
  const activeFlowRecordIdRef = useRef<string | null>(null);
  activeFlowRecordIdRef.current = activeFlowRecord?.id ?? null;

  const mergedBlocks = useMemo(() => {
    const map = new Map<string, FlowBlockDefinition>();
    for (const b of blocks) map.set(b.id, b);
    if (activeDraft?.draft_blocks) {
      for (const b of activeDraft.draft_blocks) map.set(b.id, b);
    }
    return Array.from(map.values());
  }, [blocks, activeDraft]);

  const blocksById = useMemo(() => {
    const map = new Map<string, FlowBlockDefinition>();
    for (const b of mergedBlocks) map.set(b.id, b);
    return map;
  }, [mergedBlocks]);

  const flowNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const f of flows) {
      if (f.id && f.name) map.set(f.id, f.name);
    }
    if (activeDraft?.id && activeDraft.spec?.name) {
      map.set(activeDraft.id, activeDraft.spec.name);
    }
    if (activeDraft?.flow_id && activeDraft.spec?.name) {
      map.set(activeDraft.flow_id, activeDraft.spec.name);
    }
    return map;
  }, [flows, activeDraft]);

  const hydratedRuns = useMemo(
    () =>
      runs.map((r) => ({
        ...r,
        flow_name: r.flow_name || flowNameById.get(r.flow_id) || r.flow_id,
      })),
    [runs, flowNameById],
  );

  const hydratedReplayDetail = useMemo(() => {
    if (!replayDetail) return null;
    const resolvedName =
      replayDetail.run.flow_name ||
      replayDetail.flow?.name ||
      flowNameById.get(replayDetail.run.flow_id) ||
      replayDetail.run.flow_id;
    if (replayDetail.run.flow_name === resolvedName) return replayDetail;
    return {
      ...replayDetail,
      run: { ...replayDetail.run, flow_name: resolvedName },
    };
  }, [replayDetail, flowNameById]);

  const loadAll = useCallback(
    async (isRefresh = false) => {
      const reqSlug = projectSlug;
      if (!reqSlug) return;
      const reqSeq = ++loadSeqRef.current;
      if (isRefresh) setRefreshing(true);
      else setLoading((prev) => (flowsCountRef.current === 0 ? true : prev));
      try {
        const [fetchedFlows, fetchedBlocks, fetchedDrafts, fetchedRuns] = await Promise.all([
          flowsApi.listFlows(reqSlug, 'all').catch(() => [] as FlowRecord[]),
          flowsApi.listFlowBlocks(reqSlug).catch(() => [] as FlowBlockDefinition[]),
          flowsApi.listFlowDrafts(reqSlug).catch(() => [] as FlowDraft[]),
          flowsApi.listFlowRuns({ project: reqSlug, limit: 40 }).catch(() => [] as FlowRunSummary[]),
        ]);
        if (reqSeq !== loadSeqRef.current || activeProjectSlugRef.current !== reqSlug) {
          return;
        }
        setFlows(fetchedFlows);
        setBlocks(fetchedBlocks);
        setDrafts(fetchedDrafts);
        setRuns(fetchedRuns);
        void refreshFlowRuns(reqSlug);

        // Keep active draft & active flow record synced on SSE revision bumps
        const currentDraftId = activeDraftIdRef.current;
        if (currentDraftId) {
          const updatedDraft = fetchedDrafts.find((d) => d.id === currentDraftId);
          if (updatedDraft) {
            setActiveDraft(updatedDraft);
            setEditingSpec(updatedDraft.spec);
          }
        }
        const currentFlowId = activeFlowRecordIdRef.current;
        if (currentFlowId) {
          const updatedFlow = fetchedFlows.find((f) => f.id === currentFlowId);
          if (updatedFlow) {
            setActiveFlowRecord(updatedFlow);
          }
        }
      } finally {
        if (reqSeq === loadSeqRef.current && activeProjectSlugRef.current === reqSlug) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [projectSlug, flowsApi, refreshFlowRuns],
  );

  useEffect(() => {
    activeProjectSlugRef.current = projectSlug;
    loadSeqRef.current += 1;
    flowsCountRef.current = 0;
    activeDraftIdRef.current = null;
    activeFlowRecordIdRef.current = null;
    setLoading(false);
    setFlows([]);
    setBlocks([]);
    setDrafts([]);
    setRuns([]);
    setScreenMode('home');
    setActiveFlowRecord(null);
    setEditingSpec(null);
    setActiveDraft(null);
    setDraftMessages([]);
    setCopilotOpen(false);
    setLastRealEvent(null);
    setReplayDetail(null);
    setReplayBreadcrumbs([]);
    setLiveRun(null);
    setLiveEvents([]);
    setDiffDetail(null);
    setFixturesOpen(false);
    setFixtures([]);
    setFixtureSuiteResult(null);
    setConfirmDeleteOpen(false);
    setAddBlockTarget(null);
    setCustomBlockModal({ visible: false, editingBlock: null });
    setCrystallizeModal({ visible: false, block: null, readiness: null, loading: false });
    setPackModal({ visible: false, mode: 'import', pack: null, loading: false });
    setRefreshing(false);
  }, [projectSlug]);

  useEffect(() => {
    void loadAll(false);
  }, [projectSlug, flowsRevision, loadAll]);

  // Load linked draft thread messages when a FlowDraft is active
  const activeDraftThreadId = activeDraft?.thread_id ?? null;
  useEffect(() => {
    if (!activeDraftThreadId) {
      setDraftMessages([]);
      return;
    }
    let mounted = true;
    const channelName = `thread:${activeDraftThreadId}`;
    void api
      .getThread(activeDraftThreadId)
      .then((detail) => {
        if (!mounted) return;
        const threadMsgs = Array.isArray(detail.replies) ? detail.replies : [];
        setDraftMessages(threadMsgs);
      })
      .catch(() => {
        if (!mounted) return;
        setDraftMessages(storeMessages.filter((m) => m.channel === channelName));
      });
    return () => {
      mounted = false;
    };
  }, [activeDraftThreadId, api, flowsRevision, storeMessages]);

  // Refresh active replay run if SSE fires while inspecting it
  const replayRunId = replayDetail?.run.id ?? null;
  useEffect(() => {
    if (screenMode !== 'replay' || !replayRunId) return;
    let mounted = true;
    void flowsApi
      .getFlowRun(replayRunId)
      .then((detail) => {
        if (mounted) setReplayDetail(detail);
      })
      .catch(() => {});
    return () => {
      mounted = false;
    };
  }, [screenMode, replayRunId, flowsRevision, flowsApi]);

  // Fetch latest real historical trigger event for "Dry Run with Last Real Event"
  const activeDraftIdForEvent = activeDraft?.id ?? null;
  const activeFlowIdForEvent = activeFlowRecord?.id ?? null;
  useEffect(() => {
    if (screenMode !== 'builder' || !projectSlug || deletingFlow) {
      setLastRealEvent(null);
      return;
    }
    let mounted = true;
    const req = activeDraftIdForEvent
      ? flowsApi.getDraftLastEvent(activeDraftIdForEvent)
      : activeFlowIdForEvent
        ? flowsApi.getFlowLastEvent(activeFlowIdForEvent, projectSlug)
        : null;
    if (!req) {
      setLastRealEvent(null);
      return;
    }
    void req
      .then((res) => {
        if (!mounted) return;
        setLastRealEvent(res.available && res.event ? res.event : null);
      })
      .catch(() => {
        if (mounted) setLastRealEvent(null);
      });
    return () => {
      mounted = false;
    };
  }, [
    screenMode,
    projectSlug,
    deletingFlow,
    activeDraftIdForEvent,
    activeFlowIdForEvent,
    flowsRevision,
    flowsApi,
  ]);

  // Sync Flows catalog to native iOS AppIntents / Apple Shortcuts whenever flows refresh
  useEffect(() => {
    if (flows.length === 0) return;
    void syncFlowsToAppIntents(flows).catch(() => {});
  }, [flows]);

  // Wave 1 Feature #1: Keep live Builder canvas glow + streaming events hydrated via SSE
  const activeBuilderFlowId = activeDraft?.id ?? activeFlowRecord?.id ?? null;
  useEffect(() => {
    if (screenMode !== 'builder' || !activeBuilderFlowId) return;
    const eventRunId =
      typeof lastFlowLiveEvent?.data?.run_id === 'string'
        ? lastFlowLiveEvent.data.run_id
        : undefined;
    const eventFlowId =
      typeof lastFlowLiveEvent?.data?.flow_id === 'string'
        ? lastFlowLiveEvent.data.flow_id
        : undefined;
    const eventMatchesFlow =
      Boolean(eventRunId) &&
      (!eventFlowId || eventFlowId === activeBuilderFlowId || liveRun?.id === eventRunId);
    const activeRunInList = runs.find(
      (r) =>
        r.flow_id === activeBuilderFlowId &&
        (r.status === 'running' || r.status === 'queued' || r.status === 'waiting_approval'),
    );
    const targetRunId =
      (eventMatchesFlow ? eventRunId : undefined) ??
      (liveRun &&
      (liveRun.status === 'running' ||
        liveRun.status === 'queued' ||
        liveRun.status === 'waiting_approval')
        ? liveRun.id
        : undefined) ??
      activeRunInList?.id;
    if (!targetRunId) return;
    let mounted = true;
    void flowsApi
      .getFlowRun(targetRunId)
      .then((detail) => {
        if (!mounted) return;
        if (detail.run.flow_id !== activeBuilderFlowId && detail.run.id !== liveRun?.id) return;
        setLiveRun(detail.run);
        setLiveEvents(detail.events);
      })
      .catch(() => {});
    return () => {
      mounted = false;
    };
  }, [
    screenMode,
    activeBuilderFlowId,
    lastFlowLiveEvent?.seq,
    lastFlowLiveEvent?.data,
    flowsApi,
    liveRun?.id,
    liveRun?.status,
    runs,
  ]);

  // Keep fixtures badge count hydrated for active Flow in Builder
  useEffect(() => {
    const flowIdForFixtures = activeDraft?.flow_id ?? activeFlowRecord?.id ?? null;
    if (screenMode !== 'builder' || !flowIdForFixtures || !projectSlug) {
      setFixtures([]);
      return;
    }
    let mounted = true;
    void flowsApi
      .listFlowFixtures(flowIdForFixtures, projectSlug)
      .then((list) => {
        if (mounted) setFixtures(list);
      })
      .catch(() => {
        if (mounted) setFixtures([]);
      });
    return () => {
      mounted = false;
    };
  }, [screenMode, activeDraft?.flow_id, activeFlowRecord?.id, projectSlug, flowsRevision, flowsApi]);

  const activeCount = useMemo(() => flows.filter((f) => f.enabled).length, [flows]);
  const attentionRunsCount = useMemo(
    () => runs.filter((r) => !r.is_dry_run && (r.status === 'failed' || r.status === 'waiting_approval')).length,
    [runs],
  );

  const flowSourceCounts = useMemo(() => {
    let user = 0;
    let builtin = 0;
    for (const f of flows) {
      if (f.source === 'user') user += 1;
      else builtin += 1;
    }
    return { all: flows.length, user, builtin };
  }, [flows]);

  const flowsFilterSections = useMemo<BridgeFilterSection[]>(
    () => [
      {
        id: 'source',
        label: 'Filter',
        selected: [listFilter],
        defaultValue: ['all'],
        options: [
          { id: 'all', label: 'All', count: flowSourceCounts.all, icon: 'flows' },
          { id: 'user', label: 'My Flows', count: flowSourceCounts.user, icon: 'user' },
          { id: 'builtin', label: 'Built-ins', count: flowSourceCounts.builtin, icon: 'layers' },
        ],
        onChange: (next) => {
          const picked = next[0] as FlowListFilter | undefined;
          setListFilter(picked === 'user' || picked === 'builtin' ? picked : 'all');
        },
      },
    ],
    [listFilter, flowSourceCounts],
  );

  const runsFilterSections = useMemo<BridgeFilterSection[]>(() => {
    let failed = 0;
    let waiting = 0;
    let dry = 0;
    let succeeded = 0;
    for (const r of hydratedRuns) {
      if (r.status === 'failed') failed += 1;
      if (r.status === 'waiting_approval') waiting += 1;
      if (r.is_dry_run) dry += 1;
      if (r.status === 'succeeded' || r.status === 'simulated') succeeded += 1;
    }
    return [
      {
        id: 'status',
        label: 'Status',
        selected: [runsFilter],
        defaultValue: ['all'],
        options: [
          { id: 'all', label: 'All', count: hydratedRuns.length },
          { id: 'failed', label: 'Failed', count: failed, tone: failed > 0 ? 'danger' : 'neutral' },
          {
            id: 'waiting_approval',
            label: 'Waiting Approval',
            count: waiting,
            tone: waiting > 0 ? 'warning' : 'neutral',
          },
          { id: 'dry_run', label: 'Dry Runs', count: dry, tone: 'accent' },
          { id: 'succeeded', label: 'Succeeded', count: succeeded, tone: 'success' },
        ],
        onChange: (next) => {
          setRunsFilter((next[0] as RunsFilterKey | undefined) ?? 'all');
        },
      },
    ];
  }, [hydratedRuns, runsFilter]);

  const filteredRuns = useMemo(() => {
    const q = runsSearch.trim().toLowerCase();
    return hydratedRuns.filter((r) => {
      if (runsFilter === 'failed' && r.status !== 'failed') return false;
      if (runsFilter === 'waiting_approval' && r.status !== 'waiting_approval') return false;
      if (runsFilter === 'dry_run' && !r.is_dry_run) return false;
      if (runsFilter === 'succeeded' && r.status !== 'succeeded' && r.status !== 'simulated') {
        return false;
      }
      if (!q) return true;
      const hay = [
        r.flow_name ?? '',
        r.flow_id,
        r.id,
        r.status,
        r.trigger_summary ?? '',
        r.error?.message ?? '',
      ]
        .join(' ')
        .toLowerCase();
      return hay.includes(q);
    });
  }, [hydratedRuns, runsFilter, runsSearch]);

  const blocksFilterSections = useMemo<BridgeFilterSection[]>(
    () => [
      {
        id: 'category',
        label: 'Category',
        selected: [blocksCategory],
        defaultValue: ['all'],
        options: FLOW_BLOCK_FILTER_TABS.map((tab) => ({
          id: tab.key,
          label: tab.label,
          count:
            tab.key === 'all'
              ? mergedBlocks.length
              : tab.key === 'trigger'
                ? mergedBlocks.filter((b) => b.kind === 'trigger').length
                : tab.key === 'subflows'
                  ? flows.length
                  : mergedBlocks.filter((b) => b.category === tab.key).length,
        })),
        onChange: (next) => {
          setBlocksCategory((next[0] as FlowBlockFilterKey | undefined) ?? 'all');
        },
      },
    ],
    [blocksCategory, mergedBlocks, flows.length],
  );

  const openReplayById = useCallback(
    async (runId: string, opts?: { pushBreadcrumb?: boolean; resetBreadcrumbs?: boolean }) => {
      const reqSlug = activeProjectSlugRef.current;
      try {
        const detail = await flowsApi.getFlowRun(runId);
        if (activeProjectSlugRef.current !== reqSlug) return;
        const label =
          detail.run.flow_name ||
          detail.flow?.name ||
          flowNameById.get(detail.run.flow_id) ||
          detail.run.flow_id;
        setReplayDetail(detail);
        if (opts?.pushBreadcrumb) {
          setReplayBreadcrumbs((prev) => {
            if (prev.some((b) => b.runId === runId)) return prev;
            return [...prev, { runId, label }];
          });
        } else if (opts?.resetBreadcrumbs !== false) {
          setReplayBreadcrumbs([{ runId, label }]);
        }
        setScreenMode('replay');
      } catch (err) {
        if (activeProjectSlugRef.current !== reqSlug) return;
        showToast(err instanceof Error ? err.message : 'Could not load run details', 'danger');
      }
    },
    [flowsApi, flowNameById, showToast],
  );

  const handleInspectChildRun = useCallback(
    (childRunId: string) => {
      void openReplayById(childRunId, { pushBreadcrumb: true, resetBreadcrumbs: false });
    },
    [openReplayById],
  );

  const handleSelectBreadcrumb = useCallback(
    (runId: string) => {
      setReplayBreadcrumbs((prev) => {
        const idx = prev.findIndex((b) => b.runId === runId);
        return idx >= 0 ? prev.slice(0, idx + 1) : prev;
      });
      void openReplayById(runId, { resetBreadcrumbs: false });
    },
    [openReplayById],
  );

  const handleOpenBuilder = useCallback(
    (flow: FlowRecord) => {
      setActiveFlowRecord(flow);
      setActiveDraft(null);
      setLiveRun(null);
      setLiveEvents([]);
      setEditingSpec(JSON.parse(JSON.stringify(flow.spec)) as FlowSpec);
      requestCopilotDetent('collapsed');
      setScreenMode('builder');
    },
    [requestCopilotDetent],
  );

  const handleResumeDraft = useCallback(
    (draft: FlowDraft) => {
      setActiveDraft(draft);
      setActiveFlowRecord(null);
      setLiveRun(null);
      setLiveEvents([]);
      setEditingSpec(JSON.parse(JSON.stringify(draft.spec)) as FlowSpec);
      requestCopilotDetent('half');
      setScreenMode('builder');
    },
    [requestCopilotDetent],
  );

  const handleCreateBlankFlow = useCallback(() => {
    const newId = `flow-${Math.floor(1000 + Math.random() * 8999)}`;
    const blank: FlowSpec = {
      schema: 'bridge-flow/v1',
      id: newId,
      version: '1.0.0',
      name: 'Untitled Workflow',
      description: 'Custom typed workflow built in Bridge Flows.',
      enabled: true,
      source: 'user',
      category: 'core',
      trigger: { use: 'manual.run', with: {} },
      steps: [],
    };
    setActiveFlowRecord(null);
    setActiveDraft(null);
    setLiveRun(null);
    setLiveEvents([]);
    setEditingSpec(blank);
    requestCopilotDetent('collapsed');
    setScreenMode('builder');
  }, [requestCopilotDetent]);

  const handleToggleEnabled = useCallback(
    async (flow: FlowRecord, enabled: boolean) => {
      if (busyFlowId) return;
      const reqSlug = projectSlug;
      setBusyFlowId(flow.id);
      try {
        const updated = await flowsApi.toggleFlow(flow.id, enabled, reqSlug);
        if (activeProjectSlugRef.current !== reqSlug) return;
        setFlows((prev) => prev.map((f) => (f.id === flow.id ? updated : f)));
        bumpFlowsRevision();
        showToast(`${flow.name} ${enabled ? 'enabled' : 'paused'}`, enabled ? 'success' : 'info');
      } catch (err) {
        if (activeProjectSlugRef.current !== reqSlug) return;
        showToast(err instanceof Error ? err.message : 'Failed to toggle flow', 'danger');
      } finally {
        setBusyFlowId(null);
      }
    },
    [busyFlowId, flowsApi, projectSlug, bumpFlowsRevision, showToast],
  );

  const handleCloneBuiltin = useCallback(
    async (flow: FlowRecord) => {
      if (!projectSlug || busyFlowId) return;
      const reqSlug = projectSlug;
      setBusyFlowId(flow.id);
      try {
        const cloned = await flowsApi.cloneFlow(flow.id, {
          project_slug: reqSlug,
          name: `${flow.name} (Custom)`,
        });
        if (activeProjectSlugRef.current !== reqSlug) return;
        setFlows((prev) => [cloned, ...prev]);
        setListFilter('user');
        bumpFlowsRevision();
        showToast(`Cloned "${flow.name}" to My Flows`, 'success');
        handleOpenBuilder(cloned);
      } catch (err) {
        if (activeProjectSlugRef.current !== reqSlug) return;
        showToast(err instanceof Error ? err.message : 'Failed to clone built-in flow', 'danger');
      } finally {
        setBusyFlowId(null);
      }
    },
    [projectSlug, busyFlowId, flowsApi, bumpFlowsRevision, showToast, handleOpenBuilder],
  );

  const handleRunFlow = useCallback(
    async (
      flow: FlowRecord,
      dryRun: boolean,
      opts?: { stayInBuilder?: boolean; inputs?: Record<string, unknown> },
    ) => {
      if (!projectSlug) return;
      const reqSlug = projectSlug;
      setBusyFlowId(flow.id);
      setBuilderBusy(true);
      try {
        const detail = await flowsApi.runFlow(flow.id, {
          project_slug: reqSlug,
          dry_run: dryRun,
          ...(opts?.inputs ? { inputs: opts.inputs } : {}),
        });
        if (activeProjectSlugRef.current !== reqSlug) return;
        setLiveRun(detail.run);
        setLiveEvents(detail.events);
        const label =
          detail.run.flow_name || flow.name || flowNameById.get(detail.run.flow_id) || flow.id;
        setReplayDetail(detail);
        setReplayBreadcrumbs([{ runId: detail.run.id, label }]);
        if (!opts?.stayInBuilder || detail.run.status === 'failed') {
          setScreenMode('replay');
        }
        bumpFlowsRevision();
        showToast(
          dryRun
            ? `Dry Run complete (${detail.run.mutation_plan.length} planned write${detail.run.mutation_plan.length === 1 ? '' : 's'})`
            : `Run ${detail.run.id}: ${detail.run.status}`,
          detail.run.status === 'failed' ? 'danger' : 'success',
        );
      } catch (err) {
        if (activeProjectSlugRef.current !== reqSlug) return;
        showToast(err instanceof Error ? err.message : 'Failed to execute flow', 'danger');
      } finally {
        setBusyFlowId(null);
        setBuilderBusy(false);
      }
    },
    [projectSlug, flowsApi, flowNameById, bumpFlowsRevision, showToast],
  );

  // Wave 1 Feature #6: Handle incoming `bridge://flows/...` & Siri / AppIntents deep links
  useEffect(() => {
    const key = `${deepLinkNonce}:${initialProjectSlug ?? ''}:${initialRunId ?? ''}:${initialFlowId ?? ''}:${autoRun ? '1' : '0'}:${autoDryRun ? '1' : '0'}`;
    if (!initialRunId && !initialFlowId) return;
    if (handledDeepLinkKeyRef.current === key) return;

    if (initialProjectSlug && initialProjectSlug !== projectSlug) {
      void selectProject(initialProjectSlug);
      return;
    }

    if (initialRunId) {
      handledDeepLinkKeyRef.current = key;
      void openReplayById(initialRunId);
      return;
    }

    if (initialFlowId) {
      const targetFlow = flows.find((f) => f.id === initialFlowId);
      if (!targetFlow) return;
      handledDeepLinkKeyRef.current = key;
      handleOpenBuilder(targetFlow);
      if (autoRun) {
        showToast(
          launchSource === 'shortcut'
            ? `Running "${targetFlow.name}" from Shortcut…`
            : `Running "${targetFlow.name}"…`,
          'info',
        );
        void handleRunFlow(targetFlow, autoDryRun, {
          stayInBuilder: true,
          inputs: initialRunInputs,
        });
      }
    }
  }, [
    deepLinkNonce,
    initialProjectSlug,
    initialRunId,
    initialFlowId,
    autoRun,
    autoDryRun,
    initialRunInputs,
    launchSource,
    projectSlug,
    flows,
    selectProject,
    openReplayById,
    handleOpenBuilder,
    handleRunFlow,
    showToast,
  ]);

  const handleSaveSpec = useCallback(async () => {
    if (!projectSlug || !editingSpec) return;
    const reqSlug = projectSlug;
    setBuilderBusy(true);
    try {
      const saved =
        activeFlowRecord && activeFlowRecord.source !== 'builtin'
          ? await flowsApi.updateFlow(activeFlowRecord.id, {
              project_slug: reqSlug,
              spec: editingSpec,
              name: editingSpec.name,
              description: editingSpec.description,
              enabled: editingSpec.enabled,
            })
          : await flowsApi.upsertFlow({
              project_slug: reqSlug,
              spec: { ...editingSpec, source: 'user' },
              name: editingSpec.name,
              description: editingSpec.description,
              enabled: editingSpec.enabled,
            });
      if (activeProjectSlugRef.current !== reqSlug) return;
      setActiveFlowRecord(saved);
      setEditingSpec(saved.spec);
      bumpFlowsRevision();
      showToast(`Saved "${saved.name}"`, 'success');
    } catch (err) {
      if (activeProjectSlugRef.current !== reqSlug) return;
      showToast(err instanceof Error ? err.message : 'Could not save flow', 'danger');
    } finally {
      setBuilderBusy(false);
    }
  }, [projectSlug, editingSpec, activeFlowRecord, flowsApi, bumpFlowsRevision, showToast]);

  const handleSpecChange = useCallback(
    (nextSpec: FlowSpec, editSummary: string, ops?: FlowPatchOp[]) => {
      setEditingSpec(nextSpec);
      if (activeDraft && ops && ops.length > 0) {
        void flowsApi
          .patchFlowDraft(activeDraft.id, {
            base_revision: activeDraft.revision,
            ops,
            source: 'canvas',
            summary: editSummary,
          })
          .then((updated) => {
            setActiveDraft(updated);
            setEditingSpec(updated.spec);
            bumpFlowsRevision();
          })
          .catch((err) => {
            showToast(
              err instanceof Error ? err.message : 'Draft revision conflict — refreshing',
              'warning',
            );
            void flowsApi
              .getFlowDraft(activeDraft.id)
              .then((fresh) => {
                setActiveDraft(fresh);
                setEditingSpec(fresh.spec);
              })
              .catch(() => {});
          });
      }
    },
    [activeDraft, flowsApi, bumpFlowsRevision, showToast],
  );

  const handleStartDraft = useCallback(
    async (opts: { prompt?: string; flowId?: string; agentId?: string }) => {
      if (!projectSlug) return;
      const reqSlug = projectSlug;
      setCopilotBusy(true);
      try {
        const defaultAgent =
          opts.agentId ||
          agents.find((a) => a.online)?.agent_id ||
          agents[0]?.agent_id;
        const draft = await flowsApi.createFlowDraft({
          project_slug: reqSlug,
          prompt: opts.prompt,
          flow_id: opts.flowId,
          agent_id: defaultAgent,
        });
        if (activeProjectSlugRef.current !== reqSlug) return;
        setActiveDraft(draft);
        setActiveFlowRecord(null);
        setEditingSpec(draft.spec);
        setScreenMode('builder');
        requestCopilotDetent('half');
        bumpFlowsRevision();
        showToast(`Draft session started (rev ${draft.revision})`, 'success');
      } catch (err) {
        if (activeProjectSlugRef.current !== reqSlug) return;
        showToast(err instanceof Error ? err.message : 'Could not start Flow draft', 'danger');
      } finally {
        setCopilotBusy(false);
      }
    },
    [projectSlug, agents, flowsApi, bumpFlowsRevision, requestCopilotDetent, showToast],
  );

  const handleSendRefinement = useCallback(
    async (prompt: string, agentId?: string) => {
      const trimmed = prompt.trim();
      if (!trimmed || !projectSlug) return;
      if (!activeDraft) {
        await handleStartDraft({
          prompt: trimmed,
          flowId: activeFlowRecord?.id,
          agentId,
        });
        return;
      }
      setCopilotBusy(true);
      try {
        const targetAgent =
          agentId ||
          activeDraft.assigned_agent_id ||
          agents.find((a) => a.online)?.agent_id;
        if (activeDraft.thread_id) {
          const mentionPrefix = targetAgent ? `@${targetAgent} ` : '';
          await api.postMessage({
            project_slug: projectSlug,
            channel: `thread:${activeDraft.thread_id}`,
            body: `${mentionPrefix}${trimmed}`,
            mentions: targetAgent ? [targetAgent] : [],
          });
          bumpFlowsRevision();
          showToast(
            targetAgent ? `Sent refinement to @${targetAgent}` : 'Sent refinement to draft thread',
            'success',
          );
        } else {
          showToast('Draft has no linked agent thread yet', 'warning');
        }
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to send refinement', 'danger');
      } finally {
        setCopilotBusy(false);
      }
    },
    [projectSlug, activeDraft, activeFlowRecord?.id, agents, api, handleStartDraft, bumpFlowsRevision, showToast],
  );

  const handleDryRunDraft = useCallback(
    async (opts?: { useLastRealEvent?: boolean }) => {
      if (!activeDraft) return;
      setBuilderBusy(true);
      try {
        const useLast = Boolean(opts?.useLastRealEvent);
        const detail = await flowsApi.dryRunFlowDraft(activeDraft.id, {
          ...(useLast
            ? {
                use_last_real_event: true,
                ...(lastRealEvent?.run_id
                  ? { replay_trigger_from_run_id: lastRealEvent.run_id }
                  : {}),
              }
            : {}),
        });
        setReplayDetail(detail);
        setScreenMode('replay');
        bumpFlowsRevision();
        showToast(
          useLast
            ? `Draft Dry Run w/ Last Event complete (${detail.run.mutation_plan.length} planned writes)`
            : `Draft Dry Run complete (${detail.run.mutation_plan.length} planned writes)`,
          'success',
        );
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Draft dry run failed', 'danger');
      } finally {
        setBuilderBusy(false);
      }
    },
    [activeDraft, lastRealEvent?.run_id, flowsApi, bumpFlowsRevision, showToast],
  );

  const handleDryRunWithLastEvent = useCallback(async () => {
    if (activeDraft) {
      await handleDryRunDraft({ useLastRealEvent: true });
      return;
    }
    if (!activeFlowRecord || !projectSlug) {
      showToast('Save the flow first to dry-run with a real event', 'info');
      return;
    }
    setBusyFlowId(activeFlowRecord.id);
    setBuilderBusy(true);
    try {
      const detail = await flowsApi.runFlow(activeFlowRecord.id, {
        project_slug: projectSlug,
        dry_run: true,
        use_last_real_event: true,
        ...(lastRealEvent?.run_id ? { replay_trigger_from_run_id: lastRealEvent.run_id } : {}),
      });
      setReplayDetail(detail);
      setScreenMode('replay');
      bumpFlowsRevision();
      showToast(
        `Dry Run w/ Last Event complete (${detail.run.mutation_plan.length} planned writes)`,
        'success',
      );
    } catch (err) {
      showToast(
        err instanceof Error ? err.message : 'No historical real trigger event available yet',
        'warning',
      );
    } finally {
      setBusyFlowId(null);
      setBuilderBusy(false);
    }
  }, [
    activeDraft,
    activeFlowRecord,
    projectSlug,
    lastRealEvent?.run_id,
    handleDryRunDraft,
    flowsApi,
    bumpFlowsRevision,
    showToast,
  ]);

  const handleUpdateLimits = useCallback(
    (nextLimits: FlowLimits) => {
      if (!editingSpec) return;
      const nextSpec: FlowSpec = {
        ...editingSpec,
        limits: {
          ...(editingSpec.limits ?? {}),
          ...nextLimits,
        },
      };
      handleSpecChange(nextSpec, 'updated budget & cooldown limits', [
        { op: 'set_meta', limits: nextSpec.limits ?? undefined },
      ]);
      showToast('Updated Flow limits & budget policy', 'success');
    },
    [editingSpec, handleSpecChange, showToast],
  );

  const handlePublishDraft = useCallback(async () => {
    if (!activeDraft) return;
    setBuilderBusy(true);
    try {
      const published = await flowsApi.publishFlowDraft(activeDraft.id, {
        enable: true,
        promote_blocks: true,
      });
      setActiveDraft(null);
      setActiveFlowRecord(published);
      setEditingSpec(published.spec);
      requestCopilotDetent('collapsed');
      bumpFlowsRevision();
      showToast(`Published "${published.name}"`, 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not publish draft', 'danger');
    } finally {
      setBuilderBusy(false);
    }
  }, [activeDraft, flowsApi, bumpFlowsRevision, requestCopilotDetent, showToast]);

  const handleDiscardDraft = useCallback(async () => {
    if (!activeDraft) return;
    setBuilderBusy(true);
    try {
      await flowsApi.discardFlowDraft(activeDraft.id);
      setActiveDraft(null);
      requestCopilotDetent('collapsed');
      setScreenMode('home');
      bumpFlowsRevision();
      showToast('Discarded draft', 'info');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not discard draft', 'danger');
    } finally {
      setBuilderBusy(false);
    }
  }, [activeDraft, flowsApi, bumpFlowsRevision, requestCopilotDetent, showToast]);

  const handleConfirmDeleteFlow = useCallback(async () => {
    if (deletingFlow) return;
    setDeletingFlow(true);
    try {
      const targetName = editingSpec?.name || activeFlowRecord?.name || 'Untitled Workflow';
      if (activeFlowRecord && activeFlowRecord.source === 'user') {
        await flowsApi.deleteFlow(activeFlowRecord.id, projectSlug);
        setFlows((prev) => prev.filter((f) => f.id !== activeFlowRecord.id));
        if (activeDraft) {
          await flowsApi.discardFlowDraft(activeDraft.id).catch(() => {});
          setDrafts((prev) => prev.filter((d) => d.id !== activeDraft.id));
        }
        showToast(`Deleted "${targetName}"`, 'info');
      } else if (activeDraft) {
        await flowsApi.discardFlowDraft(activeDraft.id);
        setDrafts((prev) => prev.filter((d) => d.id !== activeDraft.id));
        showToast(`Deleted draft "${targetName}"`, 'info');
      } else {
        showToast(`Discarded "${targetName}"`, 'info');
      }
      setConfirmDeleteOpen(false);
      setActiveFlowRecord(null);
      setActiveDraft(null);
      setEditingSpec(null);
      requestCopilotDetent('collapsed');
      setScreenMode('home');
      bumpFlowsRevision();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not delete workflow', 'danger');
    } finally {
      setDeletingFlow(false);
    }
  }, [
    deletingFlow,
    editingSpec?.name,
    activeFlowRecord,
    activeDraft,
    flowsApi,
    projectSlug,
    requestCopilotDetent,
    bumpFlowsRevision,
    showToast,
  ]);

  const handleInsertBlockIntoSpec = useCallback(
    (block: FlowBlockDefinition) => {
      if (!editingSpec) {
        // Adding from top-level Blocks tab opens a new draft/user flow with this block
        const step = buildStepFromBlock(block);
        const quickSpec: FlowSpec = {
          schema: 'bridge-flow/v1',
          id: `flow-${Math.floor(1000 + Math.random() * 8999)}`,
          version: '1.0.0',
          name: `${block.name} Flow`,
          description: `Workflow using ${block.id}.`,
          enabled: true,
          source: 'user',
          category: block.category,
          trigger: { use: 'manual.run', with: {} },
          steps: [step],
        };
        setActiveFlowRecord(null);
        setActiveDraft(null);
        setEditingSpec(quickSpec);
        setScreenMode('builder');
        showToast(`Created flow with "${block.name}"`, 'success');
        return;
      }
      const target = addBlockTarget ?? { index: editingSpec.steps.length };
      const newStep = buildStepFromBlock(block);
      const nextSpec = insertStepIntoSpec(editingSpec, newStep, target);
      const op: FlowPatchOp = {
        op: 'insert_step',
        step: newStep,
        index: target.index ?? null,
        parent_step_id: target.parentStepId ?? null,
        lane: target.laneKey ?? null,
      };
      setAddBlockTarget(null);
      handleSpecChange(nextSpec, `inserted "${block.name}" (${block.id})`, [op]);
      showToast(`Inserted "${block.name}"`, 'success');
    },
    [editingSpec, addBlockTarget, handleSpecChange, showToast],
  );

  const handleInsertSubFlow = useCallback(
    (subFlow: FlowRecord) => {
      const callStep: FlowStepSpec = {
        id: `call_${subFlow.id.replace(/[^a-z0-9_]/gi, '_').slice(0, 24)}_${Math.floor(10 + Math.random() * 89)}`,
        name: `Call ${subFlow.name}`,
        use: 'logic.call_flow',
        with: {
          flow_id: subFlow.id,
          inputs: {},
        },
      };
      if (!editingSpec) {
        const quickSpec: FlowSpec = {
          schema: 'bridge-flow/v1',
          id: `flow-${Math.floor(1000 + Math.random() * 8999)}`,
          version: '1.0.0',
          name: `${subFlow.name} Wrapper`,
          description: `Calls ${subFlow.name} as a nested Sub-Flow.`,
          enabled: true,
          source: 'user',
          category: 'logic',
          trigger: { use: 'manual.run', with: {} },
          steps: [callStep],
        };
        setActiveFlowRecord(null);
        setActiveDraft(null);
        setEditingSpec(quickSpec);
        setScreenMode('builder');
        showToast(`Created flow calling "${subFlow.name}"`, 'success');
        return;
      }
      const target = addBlockTarget ?? { index: editingSpec.steps.length };
      const nextSpec = insertStepIntoSpec(editingSpec, callStep, target);
      const op: FlowPatchOp = {
        op: 'insert_step',
        step: callStep,
        index: target.index ?? null,
        parent_step_id: target.parentStepId ?? null,
        lane: target.laneKey ?? null,
      };
      setAddBlockTarget(null);
      handleSpecChange(nextSpec, `inserted Sub-Flow "${subFlow.name}" (${subFlow.id})`, [op]);
      showToast(`Inserted Sub-Flow "${subFlow.name}"`, 'success');
    },
    [editingSpec, addBlockTarget, handleSpecChange, showToast],
  );

  // Wave 1 Feature #3: One-Tap Crystallize handlers
  const handleOpenCrystallize = useCallback(
    async (block: FlowBlockDefinition) => {
      if (!projectSlug) return;
      setCrystallizeModal({ visible: true, block, readiness: null, loading: true });
      try {
        const readiness = await flowsApi.getBlockCrystallizeInfo(block.id, projectSlug);
        setCrystallizeModal((prev) => ({ ...prev, readiness, loading: false }));
      } catch (err) {
        setCrystallizeModal((prev) => ({ ...prev, loading: false }));
        showToast(
          err instanceof Error ? err.message : 'Could not inspect crystallize readiness',
          'warning',
        );
      }
    },
    [flowsApi, projectSlug, showToast],
  );

  const handleVerifyCrystallize = useCallback(
    async (handler?: string) => {
      const target = crystallizeModal.block;
      if (!target || !projectSlug) {
        throw new Error('No block selected');
      }
      return flowsApi.crystallizeBlock(target.id, {
        project_slug: projectSlug,
        handler,
        dry_run_only: true,
      });
    },
    [crystallizeModal.block, flowsApi, projectSlug],
  );

  const handlePromoteCrystallize = useCallback(
    async (handler?: string) => {
      const target = crystallizeModal.block;
      if (!target || !projectSlug) {
        throw new Error('No block selected');
      }
      const res = await flowsApi.crystallizeBlock(target.id, {
        project_slug: projectSlug,
        handler,
        dry_run_only: false,
        force: true,
      });
      setBlocks((prev) => [res.block, ...prev.filter((b) => b.id !== res.block.id)]);
      setCrystallizeModal((prev) => ({
        ...prev,
        block: res.block,
        readiness: prev.readiness
          ? { ...prev.readiness, already_crystallized: true }
          : prev.readiness,
      }));
      bumpFlowsRevision();
      showToast(`Crystallized "${res.block.name}"`, 'success');
      return res;
    },
    [crystallizeModal.block, flowsApi, projectSlug, bumpFlowsRevision, showToast],
  );

  const handleRollbackCrystallize = useCallback(async () => {
    const target = crystallizeModal.block;
    if (!target || !projectSlug) {
      throw new Error('No block selected');
    }
    const restored = await flowsApi.uncrystallizeBlock(target.id, {
      project_slug: projectSlug,
    });
    setBlocks((prev) => [restored, ...prev.filter((b) => b.id !== restored.id)]);
    setCrystallizeModal((prev) => ({
      ...prev,
      block: restored,
      readiness: prev.readiness
        ? { ...prev.readiness, already_crystallized: false }
        : prev.readiness,
    }));
    bumpFlowsRevision();
    showToast(`Rolled back "${restored.name}"`, 'info');
    return restored;
  }, [crystallizeModal.block, flowsApi, projectSlug, bumpFlowsRevision, showToast]);

  // Wave 1 Feature #4: Run-to-Run Diff & Pinned Test Fixtures handlers
  const handleCompareRuns = useCallback(
    async (baseRunId: string, targetRunId: string) => {
      setDiffLoading(true);
      try {
        const diff = await flowsApi.diffFlowRuns(baseRunId, targetRunId);
        setDiffDetail(diff);
        setScreenMode('diff');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not compare runs', 'danger');
      } finally {
        setDiffLoading(false);
      }
    },
    [flowsApi, showToast],
  );

  const handleSwapDiffRuns = useCallback(() => {
    if (!diffDetail) return;
    void handleCompareRuns(diffDetail.target_run.id, diffDetail.base_run.id);
  }, [diffDetail, handleCompareRuns]);

  const handleOpenFixtures = useCallback(async () => {
    const flowId = activeDraft?.flow_id ?? activeFlowRecord?.id ?? null;
    if (!flowId || !projectSlug) {
      showToast('Save the flow first to manage pinned test fixtures', 'info');
      return;
    }
    setFixturesOpen(true);
    setFixturesLoading(true);
    setFixtureSuiteResult(null);
    try {
      const list = await flowsApi.listFlowFixtures(flowId, projectSlug);
      setFixtures(list);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not load fixtures', 'warning');
    } finally {
      setFixturesLoading(false);
    }
  }, [activeDraft?.flow_id, activeFlowRecord?.id, projectSlug, flowsApi, showToast]);

  const handlePinFixture = useCallback(
    async (run: FlowRunSummary) => {
      if (!projectSlug || pinningFixture) return;
      setPinningFixture(true);
      try {
        const label =
          run.trigger_summary ||
          `${flowNameById.get(run.flow_id) || run.flow_id} · ${run.id.slice(0, 12)}`;
        const created = await flowsApi.createFlowFixture(run.flow_id, {
          project_slug: projectSlug,
          name: label,
          source_run_id: run.id,
          expected_status: run.status,
        });
        setFixtures((prev) => [created, ...prev.filter((f) => f.id !== created.id)]);
        bumpFlowsRevision();
        showToast(`Pinned test fixture "${created.name}"`, 'success');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not pin test fixture', 'danger');
      } finally {
        setPinningFixture(false);
      }
    },
    [projectSlug, pinningFixture, flowNameById, flowsApi, bumpFlowsRevision, showToast],
  );

  const handleRunAllFixtures = useCallback(async () => {
    if (runningFixtures) return;
    setRunningFixtures(true);
    try {
      const res = activeDraft
        ? await flowsApi.runDraftFixtures(activeDraft.id)
        : activeFlowRecord
          ? await flowsApi.runFlowFixtures(activeFlowRecord.id, { project_slug: projectSlug })
          : null;
      if (res) {
        setFixtureSuiteResult(res);
        showToast(
          res.all_passed
            ? `All ${res.passed}/${res.total} fixtures passed`
            : `${res.failed}/${res.total} fixture(s) failed`,
          res.all_passed ? 'success' : 'danger',
        );
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not run test fixtures', 'danger');
    } finally {
      setRunningFixtures(false);
    }
  }, [runningFixtures, activeDraft, activeFlowRecord, flowsApi, projectSlug, showToast]);

  const handleDeleteFixture = useCallback(
    async (fixtureId: string) => {
      if (deletingFixtureId) return;
      setDeletingFixtureId(fixtureId);
      try {
        await flowsApi.deleteFlowFixture(fixtureId);
        setFixtures((prev) => prev.filter((f) => f.id !== fixtureId));
        bumpFlowsRevision();
        showToast('Removed test fixture', 'info');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not delete fixture', 'danger');
      } finally {
        setDeletingFixtureId(null);
      }
    },
    [deletingFixtureId, flowsApi, bumpFlowsRevision, showToast],
  );

  // Wave 1 Feature #6 & #8: Shortcut Link Copy + Shareable Flow Pack Export/Import
  const handleCopyShortcutLink = useCallback(async () => {
    const flowId = activeFlowRecord?.id ?? editingSpec?.id;
    if (!flowId) return;
    const url = buildFlowShortcutUrl({
      flowId,
      projectSlug,
      autoRun: true,
      dryRun: false,
      source: 'shortcut',
    });
    try {
      await Clipboard.setStringAsync(url);
      showToast(`Copied Shortcut URL (${url})`, 'success');
    } catch {
      showToast(url, 'info');
    }
  }, [activeFlowRecord?.id, editingSpec?.id, projectSlug, showToast]);

  const handleExportPack = useCallback(async () => {
    const flowId = activeFlowRecord?.id ?? activeDraft?.flow_id;
    if (!flowId || !projectSlug) {
      showToast('Save or publish the flow before exporting a Flow Pack', 'info');
      return;
    }
    setPackModal({ visible: true, mode: 'export', pack: null, loading: true });
    try {
      const pack = await flowsApi.exportFlowPack(flowId, projectSlug);
      setPackModal({ visible: true, mode: 'export', pack, loading: false });
    } catch (err) {
      setPackModal((prev) => ({ ...prev, loading: false }));
      showToast(err instanceof Error ? err.message : 'Could not export Flow Pack', 'danger');
    }
  }, [activeFlowRecord?.id, activeDraft?.flow_id, projectSlug, flowsApi, showToast]);

  const handleImportPack = useCallback(
    async (
      pack: FlowPack,
      options?: { new_flow_name?: string; new_flow_id?: string },
    ) => {
      if (!projectSlug) throw new Error('Select a project before importing a Flow Pack');
      const res = await flowsApi.importFlowPack({
        project_slug: projectSlug,
        pack,
        ...(options?.new_flow_name ? { new_flow_name: options.new_flow_name } : {}),
        ...(options?.new_flow_id ? { new_flow_id: options.new_flow_id } : {}),
      });
      setFlows((prev) => [res.flow, ...prev.filter((f) => f.id !== res.flow.id)]);
      if (res.imported_blocks.length > 0) {
        setBlocks((prev) => {
          const map = new Map(prev.map((b) => [b.id, b]));
          for (const b of res.imported_blocks) map.set(b.id, b);
          return Array.from(map.values());
        });
      }
      bumpFlowsRevision();
      setPackModal((prev) => ({ ...prev, visible: false }));
      showToast(`Imported "${res.flow.name}"`, 'success');
      handleOpenBuilder(res.flow);
      return res;
    },
    [projectSlug, flowsApi, bumpFlowsRevision, showToast, handleOpenBuilder],
  );

  const handleSaveCustomBlock = useCallback(
    async (markdown: string, _kind: FlowBlockKind, insertIntoFlow: boolean) => {
      const saved = await flowsApi.upsertFlowBlock({
        project_slug: projectSlug,
        markdown,
      });
      setBlocks((prev) => [saved, ...prev.filter((b) => b.id !== saved.id)]);
      bumpFlowsRevision();
      showToast(`Saved block ${saved.id}`, 'success');
      if (insertIntoFlow && saved.kind === 'action' && editingSpec) {
        handleInsertBlockIntoSpec(saved);
      }
    },
    [flowsApi, projectSlug, bumpFlowsRevision, showToast, editingSpec, handleInsertBlockIntoSpec],
  );

  const handleDebugWithAgent = useCallback(
    async (run: FlowRunSummary, stepId?: string) => {
      if (debuggingRunId) return;
      if (run.debug_thread_id && !stepId) {
        router.push(`/thread/${encodeURIComponent(run.debug_thread_id)}` as never);
        return;
      }
      setDebuggingRunId(run.id);
      try {
        const res = await flowsApi.debugFlowRun(run.id, {
          step_id: stepId ?? run.failed_step_id ?? undefined,
        });
        bumpFlowsRevision();
        showToast(
          res.reused ? 'Opened existing debug thread' : 'Created agent debug thread with failed run context',
          'success',
        );
        router.push(`/thread/${encodeURIComponent(res.thread_id)}` as never);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not start agent debug thread', 'danger');
      } finally {
        setDebuggingRunId(null);
      }
    },
    [debuggingRunId, flowsApi, bumpFlowsRevision, router, showToast],
  );

  const handleReplayFromStep = useCallback(
    async (fromStepId: string, inputOverrides?: Record<string, unknown>, dryRun = false) => {
      if (!replayDetail) return;
      setReplayBusy(true);
      try {
        const forked = await flowsApi.replayFlowRun(replayDetail.run.id, {
          from_step_id: fromStepId,
          input_overrides: inputOverrides,
          dry_run: dryRun,
        });
        setReplayDetail(forked);
        bumpFlowsRevision();
        showToast(`Replayed as ${forked.run.id} (${forked.run.status})`, forked.run.status === 'failed' ? 'danger' : 'success');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Replay failed', 'danger');
      } finally {
        setReplayBusy(false);
      }
    },
    [replayDetail, flowsApi, bumpFlowsRevision, showToast],
  );

  const handleApproveRun = useCallback(
    async (runId: string, approved: boolean, note?: string) => {
      setReplayBusy(true);
      try {
        const updated = await flowsApi.approveFlowRun(runId, { approved, note });
        if (replayDetail?.run.id === runId) {
          setReplayDetail(updated);
        }
        if (liveRun?.id === runId) {
          setLiveRun(updated.run);
          setLiveEvents(updated.events);
        }
        bumpFlowsRevision();
        showToast(
          approved ? 'Approved — Flow resumed' : 'Rejected — Flow halted',
          approved ? 'success' : 'warning',
        );
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not submit decision', 'danger');
      } finally {
        setReplayBusy(false);
      }
    },
    [replayDetail?.run.id, liveRun?.id, flowsApi, bumpFlowsRevision, showToast],
  );

  const openThreadById = useCallback(
    (threadId: string) => {
      router.push(`/thread/${encodeURIComponent(threadId)}` as never);
    },
    [router],
  );

  const renderCopilotInline = useCallback(
    () => (
      <FlowCopilotPanel
        visible={true}
        inline={true}
        projectSlug={projectSlug}
        activeFlow={activeFlowRecord}
        draft={activeDraft}
        agents={agents}
        messages={draftMessages}
        busy={copilotBusy}
        onClose={handleCopilotClose}
        onStartDraft={handleStartDraft}
        onSendRefinement={handleSendRefinement}
        onDryRunDraft={handleDryRunDraft}
        onPublishDraft={handlePublishDraft}
        onDiscardDraft={handleDiscardDraft}
        onOpenDraftThread={openThreadById}
      />
    ),
    [
      projectSlug,
      activeFlowRecord,
      activeDraft,
      agents,
      draftMessages,
      copilotBusy,
      handleCopilotClose,
      handleStartDraft,
      handleSendRefinement,
      handleDryRunDraft,
      handlePublishDraft,
      handleDiscardDraft,
      openThreadById,
    ],
  );

  // ===== RUN-TO-RUN DIFF VIEW =====
  if (screenMode === 'diff' && diffDetail) {
    return (
      <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.canvas }}>
        <FlowRunDiffView
          diff={diffDetail}
          isDesktop={isDesktop}
          loading={diffLoading}
          onBack={() => {
            setScreenMode('home');
            setSubTab('runs');
          }}
          onSwapRuns={handleSwapDiffRuns}
          onOpenRun={(rid) => void openReplayById(rid)}
        />
      </View>
    );
  }

  // ===== REPLAY STEPPER VIEW =====
  if (screenMode === 'replay' && hydratedReplayDetail) {
    const parentFlow = flows.find((f) => f.id === hydratedReplayDetail.run.flow_id);
    const sameFlowRuns = hydratedRuns.filter(
      (r) => r.flow_id === hydratedReplayDetail.run.flow_id && r.id !== hydratedReplayDetail.run.id,
    );
    const previousRunId = sameFlowRuns[0]?.id ?? null;
    return (
      <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.canvas }}>
        <FlowReplayInspector
          detail={hydratedReplayDetail}
          blocks={mergedBlocks}
          isDesktop={isDesktop}
          busy={replayBusy}
          debugging={debuggingRunId === hydratedReplayDetail.run.id}
          breadcrumbs={replayBreadcrumbs.length > 1 ? replayBreadcrumbs : undefined}
          onSelectBreadcrumb={handleSelectBreadcrumb}
          onInspectChildRun={handleInspectChildRun}
          onPinFixture={!hydratedReplayDetail.run.is_dry_run ? handlePinFixture : undefined}
          pinningFixture={pinningFixture}
          previousRunId={previousRunId}
          onCompareWithRun={(baseId, targetId) => void handleCompareRuns(baseId, targetId)}
          onBack={() => {
            setReplayBreadcrumbs([]);
            setScreenMode('home');
            setSubTab('runs');
          }}
          onReplayFromStep={handleReplayFromStep}
          onApproveRun={(approved, note) => handleApproveRun(hydratedReplayDetail.run.id, approved, note)}
          onRunLiveNow={
            hydratedReplayDetail.run.is_dry_run && parentFlow
              ? () => handleRunFlow(parentFlow, false)
              : undefined
          }
          onDebugWithAgent={(stepId) => handleDebugWithAgent(hydratedReplayDetail.run, stepId)}
          onOpenDebugThread={openThreadById}
        />
      </View>
    );
  }

  // ===== VISUAL WORKFLOW BUILDER VIEW =====
  if (screenMode === 'builder' && editingSpec) {
    const isReadOnlyBuiltin = Boolean(
      !activeDraft && activeFlowRecord?.source === 'builtin',
    );
    return (
      <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.canvas }}>
        <FlowBuilderView
          projectSlug={projectSlug}
          spec={editingSpec}
          blocks={mergedBlocks}
          draft={activeDraft}
          usage={activeFlowRecord?.usage ?? null}
          lastRealEvent={lastRealEvent}
          liveRun={liveRun}
          liveEvents={liveEvents}
          onApproveLiveRun={
            liveRun
              ? (approved, note) => handleApproveRun(liveRun.id, approved, note)
              : undefined
          }
          fixturesCount={fixtures.length}
          onOpenFixtures={
            activeFlowRecord || activeDraft?.flow_id
              ? () => void handleOpenFixtures()
              : undefined
          }
          onExportPack={
            activeFlowRecord || activeDraft?.flow_id
              ? () => void handleExportPack()
              : undefined
          }
          onCopyShortcutLink={() => void handleCopyShortcutLink()}
          isReadOnlyBuiltin={isReadOnlyBuiltin}
          isDesktop={isDesktop}
          busy={builderBusy}
          onBack={() => {
            setLiveRun(null);
            setLiveEvents([]);
            setScreenMode('home');
            requestCopilotDetent('collapsed');
          }}
          onSpecChange={handleSpecChange}
          onSaveFlow={handleSaveSpec}
          onDryRun={() => {
            if (activeDraft) {
              void handleDryRunDraft();
            } else if (activeFlowRecord) {
              void handleRunFlow(activeFlowRecord, true);
            } else {
              void handleSaveSpec();
            }
          }}
          onDryRunWithLastEvent={
            lastRealEvent ? () => void handleDryRunWithLastEvent() : undefined
          }
          onUpdateLimits={isReadOnlyBuiltin ? undefined : handleUpdateLimits}
          onRunLive={() => {
            if (activeFlowRecord) {
              void handleRunFlow(activeFlowRecord, false, { stayInBuilder: true });
            } else {
              showToast('Save or publish the flow before running live', 'info');
            }
          }}
          onCloneBuiltin={
            isReadOnlyBuiltin && activeFlowRecord
              ? () => handleCloneBuiltin(activeFlowRecord)
              : undefined
          }
          onDeleteFlow={isReadOnlyBuiltin ? undefined : () => setConfirmDeleteOpen(true)}
          onOpenAddBlock={(target) => setAddBlockTarget(target)}
          onOpenBlockYaml={(block) =>
            setCustomBlockModal({ visible: true, editingBlock: block })
          }
          onOpenCopilot={() => requestCopilotDetent('half')}
          onPublishDraft={activeDraft ? handlePublishDraft : undefined}
          onDiscardDraft={activeDraft ? handleDiscardDraft : undefined}
          onDryRunDraft={activeDraft ? handleDryRunDraft : undefined}
          renderCopilotDock={isDesktop ? renderCopilotInline : undefined}
        />

        {/* Mobile Persistent Resizable Copilot Drawer (peeks cleanly above iOS Liquid Glass navbar when minimized) */}
        {!isDesktop ? (
          <FlowCopilotPanel
            visible={copilotOpen}
            inline={false}
            persistentDrawer={true}
            defaultOpenDetent="half"
            snapRequest={copilotSnapRequest}
            onDetentChange={handleCopilotDetentChange}
            projectSlug={projectSlug}
            activeFlow={activeFlowRecord}
            draft={activeDraft}
            agents={agents}
            messages={draftMessages}
            busy={copilotBusy}
            onClose={handleCopilotClose}
            onStartDraft={handleStartDraft}
            onSendRefinement={handleSendRefinement}
            onDryRunDraft={handleDryRunDraft}
            onPublishDraft={handlePublishDraft}
            onDiscardDraft={handleDiscardDraft}
            onOpenDraftThread={openThreadById}
          />
        ) : null}

        <FlowAddBlockModal
          visible={addBlockTarget !== null}
          blocks={mergedBlocks}
          subFlows={flows}
          excludeFlowId={activeFlowRecord?.id ?? editingSpec.id}
          onClose={() => setAddBlockTarget(null)}
          onSelectBlock={handleInsertBlockIntoSpec}
          onSelectSubFlow={handleInsertSubFlow}
          onInspectBlock={(block) =>
            setCustomBlockModal({ visible: true, editingBlock: block })
          }
          onOpenCreateBlock={() => {
            setCustomBlockModal({ visible: true, editingBlock: null });
          }}
        />

        <FlowCustomBlockModal
          visible={customBlockModal.visible}
          editingBlock={customBlockModal.editingBlock}
          canInsertIntoFlow={true}
          onClose={() => setCustomBlockModal({ visible: false, editingBlock: null })}
          onTestBlock={(md) => flowsApi.testFlowBlock({ project_slug: projectSlug, markdown: md })}
          onSaveBlock={handleSaveCustomBlock}
        />

        <FlowPackModal
          visible={packModal.visible}
          mode={packModal.mode}
          pack={packModal.pack}
          loading={packModal.loading}
          onClose={() => setPackModal((prev) => ({ ...prev, visible: false }))}
          onCopySuccess={(msg) => showToast(msg, 'success')}
          onImportPack={handleImportPack}
        />

        <FlowFixturesPanel
          visible={fixturesOpen}
          flowName={editingSpec.name || activeFlowRecord?.name || 'Flow'}
          fixtures={fixtures}
          suiteResult={fixtureSuiteResult}
          loading={fixturesLoading}
          runningSuite={runningFixtures}
          deletingFixtureId={deletingFixtureId}
          onClose={() => setFixturesOpen(false)}
          onRunAllFixtures={handleRunAllFixtures}
          onDeleteFixture={handleDeleteFixture}
          onInspectRun={(rid) => {
            setFixturesOpen(false);
            void openReplayById(rid);
          }}
        />

        {/* Delete Workflow Confirmation Modal */}
        <Modal
          visible={confirmDeleteOpen}
          transparent
          animationType="fade"
          onRequestClose={() => setConfirmDeleteOpen(false)}
        >
          <Pressable
            onPress={() => !deletingFlow && setConfirmDeleteOpen(false)}
            style={{
              flex: 1,
              backgroundColor: 'rgba(2, 6, 23, 0.72)',
              alignItems: 'center',
              justifyContent: 'center',
              padding: spacing.lg,
            }}
          >
            <Pressable
              onPress={() => {}}
              style={{
                width: '100%',
                maxWidth: 380,
                backgroundColor: colors.surface,
                borderRadius: radius.lg,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: colors.border,
                padding: spacing.lg,
                gap: spacing.md,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
                <Icon name="trash" size={18} color={colors.danger} />
                <Text style={[typography.headline, { color: colors.text, flex: 1 }]}>
                  Delete Workflow?
                </Text>
              </View>
              <Text style={[typography.subhead, { color: colors.textSecondary, lineHeight: 20 }]}>
                {`Remove "${editingSpec.name || 'Untitled Workflow'}"${activeFlowRecord?.source === 'user' ? ' permanently from this project' : ''}? This action cannot be undone.`}
              </Text>
              <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.xs + 2 }}>
                <Pressable
                  accessibilityRole="button"
                  disabled={deletingFlow}
                  onPress={() => setConfirmDeleteOpen(false)}
                  style={({ pressed }) => ({
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.surfaceRaised,
                    alignItems: 'center',
                    justifyContent: 'center',
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                    Cancel
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Confirm delete workflow"
                  disabled={deletingFlow}
                  onPress={() => void handleConfirmDeleteFlow()}
                  style={({ pressed }) => ({
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.danger,
                    alignItems: 'center',
                    justifyContent: 'center',
                    opacity: deletingFlow ? 0.5 : pressed ? 0.82 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: '#ffffff', fontWeight: '700' }]}>
                    {deletingFlow ? 'Deleting…' : 'Delete Workflow'}
                  </Text>
                </Pressable>
              </View>
            </Pressable>
          </Pressable>
        </Modal>
      </View>
    );
  }

  // ===== FLOWS HOME VIEW (Flows | Runs | Blocks) =====
  return (
    <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.canvas }}>
      {/* Unified Pinned Header Container: Title + Segmented Sub-tabs + Single-Row Search & Filter Dropdown */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          paddingHorizontal: spacing.lg,
          paddingTop: spacing.md,
          paddingBottom: spacing.sm + 2,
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 120 }}>
            <Text style={[typography.title, { color: colors.text }]}>Flows</Text>
            <Badge
              label={`${activeCount} active`}
              tone={activeCount > 0 ? 'success' : 'muted'}
            />
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Import Flow Pack"
              testID="flows-import-pack-btn"
              onPress={() =>
                setPackModal({ visible: true, mode: 'import', pack: null, loading: false })
              }
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 32,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.full,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Icon name="upload" size={13} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Import
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              onPress={handleCreateBlankFlow}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 32,
                paddingHorizontal: spacing.md,
                borderRadius: radius.full,
                backgroundColor: colors.accent,
                opacity: pressed ? 0.82 : 1,
              })}
            >
              <Icon name="plus" size={13} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                New Flow
              </Text>
            </Pressable>
          </View>
        </View>

        {/* Segmented Sub-tabs: Flows | Runs | Blocks */}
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
          {(
            [
              { key: 'flows', label: 'Flows', count: flows.length, icon: 'flows' as const },
              {
                key: 'runs',
                label: 'Runs',
                count: attentionRunsCount > 0 ? attentionRunsCount : runs.length,
                attention: attentionRunsCount > 0,
                icon: 'clock' as const,
              },
              { key: 'blocks', label: 'Blocks', count: mergedBlocks.length, icon: 'layers' as const },
            ] as const
          ).map((tab) => {
            const active = subTab === tab.key;
            return (
              <Pressable
                key={tab.key}
                accessibilityRole="tab"
                accessibilityState={{ selected: active }}
                onPress={() => setSubTab(tab.key)}
                style={{
                  flex: 1,
                  minHeight: 34,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: 5,
                  paddingHorizontal: spacing.xs,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  backgroundColor: active ? colors.accentSoft : 'transparent',
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : 'transparent',
                }}
              >
                <Icon
                  name={tab.icon}
                  size={13}
                  color={active ? colors.accent : colors.textSecondary}
                />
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
                  {tab.label}
                </Text>
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    {
                      fontSize: 11,
                      color:
                        'attention' in tab && tab.attention
                          ? colors.danger
                          : active
                            ? colors.accent
                            : colors.textMuted,
                      fontWeight: '700',
                    },
                  ]}
                >
                  {tab.count}
                </Text>
              </Pressable>
            );
          })}
        </View>

        {/* Single-Row Search (with Search Glyph) + BridgeFilterDropdown inside same header container */}
        {subTab === 'flows' ? (
          <View style={{ gap: spacing.xs }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
              <View
                style={{
                  flex: 1,
                  minWidth: 0,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.xs + 2,
                  backgroundColor: colors.canvas,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: flowsSearch.trim() ? colors.accentBorder : colors.border,
                  paddingLeft: spacing.md,
                  paddingRight: spacing.xs + 2,
                  minHeight: 38,
                }}
              >
                <Icon name="search" size={15} color={colors.textMuted} />
                <BridgeTextInput
                  value={flowsSearch}
                  onChangeText={setFlowsSearch}
                  placeholder="Search flows…"
                  placeholderTextColor={colors.textMuted}
                  autoCorrect={false}
                  autoCapitalize="none"
                  returnKeyType="search"
                  style={{
                    flex: 1,
                    alignSelf: 'stretch',
                    color: colors.text,
                    fontSize: 14,
                    paddingVertical: 0,
                    minWidth: 0,
                  }}
                />
                {flowsSearch.length > 0 ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Clear flows search"
                    onPress={() => setFlowsSearch('')}
                    hitSlop={8}
                    style={({ pressed }) => ({
                      width: 24,
                      height: 24,
                      borderRadius: radius.full,
                      alignItems: 'center',
                      justifyContent: 'center',
                      backgroundColor: colors.neutralSoft,
                      opacity: pressed ? 0.7 : 1,
                    })}
                  >
                    <Icon name="close" size={12} color={colors.textSecondary} />
                  </Pressable>
                ) : null}
              </View>
              <BridgeFilterDropdown sections={flowsFilterSections} align="right" compact />
            </View>
            <BridgeFilterActiveTags sections={flowsFilterSections} />
          </View>
        ) : subTab === 'runs' ? (
          <View style={{ gap: spacing.xs }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
              <View
                style={{
                  flex: 1,
                  minWidth: 0,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.xs + 2,
                  backgroundColor: colors.canvas,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: runsSearch.trim() ? colors.accentBorder : colors.border,
                  paddingLeft: spacing.md,
                  paddingRight: spacing.xs + 2,
                  minHeight: 38,
                }}
              >
                <Icon name="search" size={15} color={colors.textMuted} />
                <BridgeTextInput
                  value={runsSearch}
                  onChangeText={setRunsSearch}
                  placeholder="Search runs…"
                  placeholderTextColor={colors.textMuted}
                  autoCorrect={false}
                  autoCapitalize="none"
                  returnKeyType="search"
                  style={{
                    flex: 1,
                    alignSelf: 'stretch',
                    color: colors.text,
                    fontSize: 14,
                    paddingVertical: 0,
                    minWidth: 0,
                  }}
                />
                {runsSearch.length > 0 ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Clear runs search"
                    onPress={() => setRunsSearch('')}
                    hitSlop={8}
                    style={({ pressed }) => ({
                      width: 24,
                      height: 24,
                      borderRadius: radius.full,
                      alignItems: 'center',
                      justifyContent: 'center',
                      backgroundColor: colors.neutralSoft,
                      opacity: pressed ? 0.7 : 1,
                    })}
                  >
                    <Icon name="close" size={12} color={colors.textSecondary} />
                  </Pressable>
                ) : null}
              </View>
              <BridgeFilterDropdown sections={runsFilterSections} align="right" compact />
            </View>
            <BridgeFilterActiveTags sections={runsFilterSections} />
          </View>
        ) : subTab === 'blocks' ? (
          <View style={{ gap: spacing.xs }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
              <View
                style={{
                  flex: 1,
                  minWidth: 0,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.xs + 2,
                  backgroundColor: colors.canvas,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: blocksSearch.trim() ? colors.accentBorder : colors.border,
                  paddingLeft: spacing.md,
                  paddingRight: spacing.xs + 2,
                  minHeight: 38,
                }}
              >
                <Icon name="search" size={15} color={colors.textMuted} />
                <BridgeTextInput
                  value={blocksSearch}
                  onChangeText={setBlocksSearch}
                  placeholder="Search triggers & actions…"
                  placeholderTextColor={colors.textMuted}
                  autoCorrect={false}
                  autoCapitalize="none"
                  returnKeyType="search"
                  style={{
                    flex: 1,
                    alignSelf: 'stretch',
                    color: colors.text,
                    fontSize: 14,
                    paddingVertical: 0,
                    minWidth: 0,
                  }}
                />
                {blocksSearch.length > 0 ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Clear blocks search"
                    onPress={() => setBlocksSearch('')}
                    hitSlop={8}
                    style={({ pressed }) => ({
                      width: 24,
                      height: 24,
                      borderRadius: radius.full,
                      alignItems: 'center',
                      justifyContent: 'center',
                      backgroundColor: colors.neutralSoft,
                      opacity: pressed ? 0.7 : 1,
                    })}
                  >
                    <Icon name="close" size={12} color={colors.textSecondary} />
                  </Pressable>
                ) : null}
              </View>
              <BridgeFilterDropdown sections={blocksFilterSections} align="right" compact />
            </View>
            <BridgeFilterActiveTags sections={blocksFilterSections} />
          </View>
        ) : null}
      </View>

      {/* Active Sub-Tab Body */}
      <View style={{ flex: 1, minHeight: 0 }}>
        {subTab === 'flows' ? (
          <FlowsListView
            flows={flows}
            drafts={drafts}
            blocksById={blocksById}
            filter={listFilter}
            search={flowsSearch}
            loading={loading}
            refreshing={refreshing}
            busyFlowId={busyFlowId}
            onRefresh={() => void loadAll(true)}
            onResumeDraft={handleResumeDraft}
            onOpenBuilder={handleOpenBuilder}
            onToggleEnabled={(f, en) => void handleToggleEnabled(f, en)}
            onCloneBuiltin={(f) => void handleCloneBuiltin(f)}
            onDryRun={(f) => void handleRunFlow(f, true)}
            onRunLive={(f) => void handleRunFlow(f, false)}
            onInspectRun={(rid) => void openReplayById(rid)}
            onDebugFailedRun={(rid) => {
              const run = runs.find((r) => r.id === rid);
              if (run) void handleDebugWithAgent(run);
              else void openReplayById(rid);
            }}
          />
        ) : subTab === 'runs' ? (
          <FlowRunsView
            runs={filteredRuns}
            hideFilterBar={true}
            loading={loading}
            refreshing={refreshing}
            debuggingRunId={debuggingRunId}
            onRefresh={() => void loadAll(true)}
            onSelectRun={(run) => void openReplayById(run.id)}
            onApproveRun={(runId, approved) => handleApproveRun(runId, approved)}
            onDebugWithAgent={handleDebugWithAgent}
            onCompareRuns={(baseId, targetId) => void handleCompareRuns(baseId, targetId)}
          />
        ) : (
          <FlowBlockLibrary
            blocks={mergedBlocks}
            subFlows={flows}
            search={blocksSearch}
            category={blocksCategory}
            hideSearchHeader={true}
            refreshing={refreshing}
            onRefresh={() => void loadAll(true)}
            onInspectBlock={(block) =>
              setCustomBlockModal({ visible: true, editingBlock: block })
            }
            onCrystallizeBlock={(block) => void handleOpenCrystallize(block)}
            onSelectBlock={handleInsertBlockIntoSpec}
            onSelectSubFlow={handleInsertSubFlow}
            onOpenCreateBlock={() =>
              setCustomBlockModal({ visible: true, editingBlock: null })
            }
          />
        )}
      </View>

      <FlowCustomBlockModal
        visible={customBlockModal.visible}
        editingBlock={customBlockModal.editingBlock}
        canInsertIntoFlow={false}
        onClose={() => setCustomBlockModal({ visible: false, editingBlock: null })}
        onTestBlock={(md) => flowsApi.testFlowBlock({ project_slug: projectSlug, markdown: md })}
        onSaveBlock={handleSaveCustomBlock}
      />

      <FlowCrystallizeModal
        visible={crystallizeModal.visible}
        block={crystallizeModal.block}
        readiness={crystallizeModal.readiness}
        loading={crystallizeModal.loading}
        onClose={() => setCrystallizeModal((prev) => ({ ...prev, visible: false }))}
        onVerify={handleVerifyCrystallize}
        onPromote={handlePromoteCrystallize}
        onRollback={handleRollbackCrystallize}
      />

      <FlowPackModal
        visible={packModal.visible}
        mode={packModal.mode}
        pack={packModal.pack}
        loading={packModal.loading}
        onClose={() => setPackModal((prev) => ({ ...prev, visible: false }))}
        onCopySuccess={(msg) => showToast(msg, 'success')}
        onImportPack={handleImportPack}
      />
    </View>
  );
}
