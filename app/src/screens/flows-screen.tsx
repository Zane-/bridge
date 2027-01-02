import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { Pressable, Text, useWindowDimensions, View } from 'react-native';

import { Badge } from '@/components/badge';
import {
  FlowAddBlockModal,
  FlowBlockLibrary,
} from '@/components/flows/flow-block-library';
import { FlowBuilderView } from '@/components/flows/flow-builder-view';
import { FlowCopilotPanel } from '@/components/flows/flow-copilot-panel';
import { FlowCustomBlockModal } from '@/components/flows/flow-custom-block-modal';
import { FlowReplayInspector } from '@/components/flows/flow-replay-inspector';
import { FlowRunsView } from '@/components/flows/flow-runs-view';
import { FlowsListView } from '@/components/flows/flows-list-view';
import { Icon } from '@/components/icon';
import type { FlowCopilotDrawerDetent } from '@/lib/flows-helpers';
import { useBridgeStore } from '@/state/bridge-store';
import { DESKTOP_BREAKPOINT, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Message } from '@/types/bridge';
import type {
  FlowBlockDefinition,
  FlowBlockKind,
  FlowDraft,
  FlowLastTriggerEvent,
  FlowLimits,
  FlowListFilter,
  FlowPatchOp,
  FlowRecord,
  FlowRunDetail,
  FlowRunSummary,
  FlowSpec,
  FlowStepSpec,
} from '@/types/flows';

type FlowsSubTab = 'flows' | 'runs' | 'blocks';
type FlowsScreenMode = 'home' | 'builder' | 'replay';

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

export function FlowsScreen() {
  const { colors } = useAppTheme();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const router = useRouter();
  const {
    api,
    flowsApi,
    activeProjectSlug,
    agents,
    messages: storeMessages,
    flowsRevision,
    bumpFlowsRevision,
    refreshFlowRuns,
    showToast,
  } = useBridgeStore();

  const [subTab, setSubTab] = useState<FlowsSubTab>('flows');
  const [screenMode, setScreenMode] = useState<FlowsScreenMode>('home');
  const [listFilter, setListFilter] = useState<FlowListFilter>('all');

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

  // Replay & Debug state
  const [replayDetail, setReplayDetail] = useState<FlowRunDetail | null>(null);
  const [replayBusy, setReplayBusy] = useState(false);
  const [debuggingRunId, setDebuggingRunId] = useState<string | null>(null);

  // Modals
  const [addBlockTarget, setAddBlockTarget] = useState<InsertTarget | null>(null);
  const [customBlockModal, setCustomBlockModal] = useState<{
    visible: boolean;
    editingBlock: FlowBlockDefinition | null;
  }>({ visible: false, editingBlock: null });

  const projectSlug = activeProjectSlug || '';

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
      if (!projectSlug) return;
      if (isRefresh) setRefreshing(true);
      else setLoading((prev) => (flows.length === 0 ? true : prev));
      try {
        const [fetchedFlows, fetchedBlocks, fetchedDrafts, fetchedRuns] = await Promise.all([
          flowsApi.listFlows(projectSlug, 'all').catch(() => [] as FlowRecord[]),
          flowsApi.listFlowBlocks(projectSlug).catch(() => [] as FlowBlockDefinition[]),
          flowsApi.listFlowDrafts(projectSlug).catch(() => [] as FlowDraft[]),
          flowsApi.listFlowRuns({ project: projectSlug, limit: 40 }).catch(() => [] as FlowRunSummary[]),
        ]);
        setFlows(fetchedFlows);
        setBlocks(fetchedBlocks);
        setDrafts(fetchedDrafts);
        setRuns(fetchedRuns);
        void refreshFlowRuns(projectSlug);

        // Keep active draft & active flow record synced on SSE revision bumps
        if (activeDraft?.id) {
          const updatedDraft = fetchedDrafts.find((d) => d.id === activeDraft.id);
          if (updatedDraft) {
            setActiveDraft(updatedDraft);
            setEditingSpec(updatedDraft.spec);
          }
        }
        if (activeFlowRecord?.id) {
          const updatedFlow = fetchedFlows.find((f) => f.id === activeFlowRecord.id);
          if (updatedFlow) {
            setActiveFlowRecord(updatedFlow);
          }
        }
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [projectSlug, flowsApi, refreshFlowRuns, activeDraft?.id, activeFlowRecord?.id, flows.length],
  );

  useEffect(() => {
    void loadAll(false);
  }, [projectSlug, flowsRevision]); // eslint-disable-line react-hooks/exhaustive-deps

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
    if (screenMode !== 'builder' || !projectSlug) {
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
  }, [screenMode, projectSlug, activeDraftIdForEvent, activeFlowIdForEvent, flowsRevision, flowsApi]);

  const activeCount = useMemo(() => flows.filter((f) => f.enabled).length, [flows]);
  const attentionRunsCount = useMemo(
    () => runs.filter((r) => !r.is_dry_run && (r.status === 'failed' || r.status === 'waiting_approval')).length,
    [runs],
  );

  const openReplayById = useCallback(
    async (runId: string) => {
      try {
        const detail = await flowsApi.getFlowRun(runId);
        setReplayDetail(detail);
        setScreenMode('replay');
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not load run details', 'danger');
      }
    },
    [flowsApi, showToast],
  );

  const handleOpenBuilder = useCallback(
    (flow: FlowRecord) => {
      setActiveFlowRecord(flow);
      setActiveDraft(null);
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
    setEditingSpec(blank);
    requestCopilotDetent('collapsed');
    setScreenMode('builder');
  }, [requestCopilotDetent]);

  const handleToggleEnabled = useCallback(
    async (flow: FlowRecord, enabled: boolean) => {
      if (busyFlowId) return;
      setBusyFlowId(flow.id);
      try {
        const updated = await flowsApi.toggleFlow(flow.id, enabled, projectSlug);
        setFlows((prev) => prev.map((f) => (f.id === flow.id ? updated : f)));
        bumpFlowsRevision();
        showToast(`${flow.name} ${enabled ? 'enabled' : 'paused'}`, enabled ? 'success' : 'info');
      } catch (err) {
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
      setBusyFlowId(flow.id);
      try {
        const cloned = await flowsApi.cloneFlow(flow.id, {
          project_slug: projectSlug,
          name: `${flow.name} (Custom)`,
        });
        setFlows((prev) => [cloned, ...prev]);
        setListFilter('user');
        bumpFlowsRevision();
        showToast(`Cloned "${flow.name}" to My Flows`, 'success');
        handleOpenBuilder(cloned);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to clone built-in flow', 'danger');
      } finally {
        setBusyFlowId(null);
      }
    },
    [projectSlug, busyFlowId, flowsApi, bumpFlowsRevision, showToast, handleOpenBuilder],
  );

  const handleRunFlow = useCallback(
    async (flow: FlowRecord, dryRun: boolean) => {
      if (!projectSlug) return;
      setBusyFlowId(flow.id);
      setBuilderBusy(true);
      try {
        const detail = await flowsApi.runFlow(flow.id, {
          project_slug: projectSlug,
          dry_run: dryRun,
        });
        setReplayDetail(detail);
        setScreenMode('replay');
        bumpFlowsRevision();
        showToast(
          dryRun
            ? `Dry Run complete (${detail.run.mutation_plan.length} planned write${detail.run.mutation_plan.length === 1 ? '' : 's'})`
            : `Run ${detail.run.id}: ${detail.run.status}`,
          detail.run.status === 'failed' ? 'danger' : 'success',
        );
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to execute flow', 'danger');
      } finally {
        setBusyFlowId(null);
        setBuilderBusy(false);
      }
    },
    [projectSlug, flowsApi, bumpFlowsRevision, showToast],
  );

  const handleSaveSpec = useCallback(async () => {
    if (!projectSlug || !editingSpec) return;
    setBuilderBusy(true);
    try {
      const saved =
        activeFlowRecord && activeFlowRecord.source !== 'builtin'
          ? await flowsApi.updateFlow(activeFlowRecord.id, {
              project_slug: projectSlug,
              spec: editingSpec,
              name: editingSpec.name,
              description: editingSpec.description,
              enabled: editingSpec.enabled,
            })
          : await flowsApi.upsertFlow({
              project_slug: projectSlug,
              spec: { ...editingSpec, source: 'user' },
              name: editingSpec.name,
              description: editingSpec.description,
              enabled: editingSpec.enabled,
            });
      setActiveFlowRecord(saved);
      setEditingSpec(saved.spec);
      bumpFlowsRevision();
      showToast(`Saved "${saved.name}"`, 'success');
    } catch (err) {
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
      setCopilotBusy(true);
      try {
        const defaultAgent =
          opts.agentId ||
          agents.find((a) => a.online)?.agent_id ||
          agents[0]?.agent_id;
        const draft = await flowsApi.createFlowDraft({
          project_slug: projectSlug,
          prompt: opts.prompt,
          flow_id: opts.flowId,
          agent_id: defaultAgent,
        });
        setActiveDraft(draft);
        setActiveFlowRecord(null);
        setEditingSpec(draft.spec);
        setScreenMode('builder');
        requestCopilotDetent('half');
        bumpFlowsRevision();
        showToast(`Draft session started (rev ${draft.revision})`, 'success');
      } catch (err) {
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
    [replayDetail?.run.id, flowsApi, bumpFlowsRevision, showToast],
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

  // ===== REPLAY STEPPER VIEW =====
  if (screenMode === 'replay' && hydratedReplayDetail) {
    const parentFlow = flows.find((f) => f.id === hydratedReplayDetail.run.flow_id);
    return (
      <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.canvas }}>
        <FlowReplayInspector
          detail={hydratedReplayDetail}
          blocks={mergedBlocks}
          isDesktop={isDesktop}
          busy={replayBusy}
          debugging={debuggingRunId === hydratedReplayDetail.run.id}
          onBack={() => {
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
          isReadOnlyBuiltin={isReadOnlyBuiltin}
          isDesktop={isDesktop}
          busy={builderBusy}
          onBack={() => {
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
              void handleRunFlow(activeFlowRecord, false);
            } else {
              showToast('Save or publish the flow before running live', 'info');
            }
          }}
          onCloneBuiltin={
            isReadOnlyBuiltin && activeFlowRecord
              ? () => handleCloneBuiltin(activeFlowRecord)
              : undefined
          }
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

        {/* Mobile Persistent Resizable Co-pilot Drawer (peeks cleanly above iOS Liquid Glass navbar when minimized) */}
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
          onClose={() => setAddBlockTarget(null)}
          onSelectBlock={handleInsertBlockIntoSpec}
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
      </View>
    );
  }

  // ===== FLOWS HOME VIEW (Flows | Runs | Blocks) =====
  return (
    <View style={{ flex: 1, minHeight: 0, backgroundColor: colors.canvas }}>
      {/* Top Header + Segmented Sub-tabs */}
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
              onPress={() => void handleStartDraft({})}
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
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Icon name="sparkles" size={13} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                Draft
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
      </View>

      {/* Active Sub-Tab Body */}
      <View style={{ flex: 1, minHeight: 0 }}>
        {subTab === 'flows' ? (
          <FlowsListView
            flows={flows}
            drafts={drafts}
            blocksById={blocksById}
            filter={listFilter}
            onChangeFilter={setListFilter}
            loading={loading}
            refreshing={refreshing}
            busyFlowId={busyFlowId}
            onRefresh={() => void loadAll(true)}
            onDraftWithAgent={(prompt) => void handleStartDraft({ prompt })}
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
            runs={hydratedRuns}
            loading={loading}
            refreshing={refreshing}
            debuggingRunId={debuggingRunId}
            onRefresh={() => void loadAll(true)}
            onSelectRun={(run) => void openReplayById(run.id)}
            onApproveRun={(runId, approved) => handleApproveRun(runId, approved)}
            onDebugWithAgent={handleDebugWithAgent}
          />
        ) : (
          <FlowBlockLibrary
            blocks={mergedBlocks}
            refreshing={refreshing}
            onRefresh={() => void loadAll(true)}
            onInspectBlock={(block) =>
              setCustomBlockModal({ visible: true, editingBlock: block })
            }
            onSelectBlock={handleInsertBlockIntoSpec}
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
    </View>
  );
}
