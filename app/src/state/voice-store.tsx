import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';

import { ApiError } from '@/lib/api';
import {
  CAPTION_STALE_MS,
  TRANSCRIPT_PAGE_LIMIT,
  dropNonFinalCaptions,
  fetchTranscriptPages,
  getActiveCallForProject,
  hasAgentLeftCall,
  isDefiniteVoiceUnavailable,
  isVoiceRouteDisabledStatus,
  mergeCallCaption,
  mergeSavedTranscript,
  pruneStaleLiveCaptions,
  reconcileCallLiveCaptions,
  upsertCall,
  upsertCallProposal,
  utteranceKey,
} from '@/lib/voice';
import { voiceMediaAdapter, type VoiceMicMode } from '@/lib/voice-media';
import { useBridgeStore } from '@/state/bridge-store';
import type {
  Call,
  CallLine,
  CallProposal,
  CreateCallProposalInput,
  EditCallProposalInput,
  HubEvent,
} from '@/types/bridge';

export interface VoiceAvailabilityValue {
  voiceChecked: boolean;
  voiceEnabled: boolean;
  activeCall: Call | null;
}

export interface VoiceCaptionsValue {
  lines: CallLine[];
  updatedAtByKey: Record<string, number>;
}

interface VoiceCaptionsContextValue {
  linesByCallId: Record<string, CallLine[]>;
  captionUpdatedAtByCallId: Record<string, Record<string, number>>;
}

export interface VoiceStoreValue {
  voiceChecked: boolean;
  voiceEnabled: boolean;
  calls: Call[];
  activeCall: Call | null;
  callsById: Record<string, Call>;
  proposalsByCallId: Record<string, CallProposal[]>;
  loadingCalls: boolean;
  busyCallId: string | null;
  mediaAvailable: boolean;
  mediaUnavailableReason: string | null;
  micMode: VoiceMicMode;
  micMuted: boolean;
  pttHeld: boolean;
  disclosureOpen: boolean;
  setMicMode: (mode: VoiceMicMode) => void;
  toggleMicMuted: () => void;
  setPttHeld: (held: boolean) => void;
  setDisclosureOpen: (open: boolean) => void;
  registerOpenCall: (callId: string) => () => void;
  refreshVoice: () => Promise<Call | null>;
  refreshCalls: (projectSlug?: string) => Promise<Call[]>;
  loadCallBundle: (
    callId: string,
    opts?: { dropLiveCaptions?: boolean },
  ) => Promise<Call | null>;
  refreshCallProposals: (callId: string) => Promise<CallProposal[]>;
  startCall: (title?: string, projectSlug?: string) => Promise<Call>;
  joinCall: (callId: string) => Promise<Call>;
  leaveCall: (callId: string) => Promise<Call>;
  endCall: (callId: string) => Promise<Call>;
  inviteAgent: (callId: string, agentId: string) => Promise<Call>;
  removeAgent: (callId: string, agentId: string) => Promise<Call>;
  createProposal: (callId: string, input: CreateCallProposalInput) => Promise<CallProposal>;
  editProposal: (
    callId: string,
    proposalId: string,
    input: EditCallProposalInput,
  ) => Promise<CallProposal>;
  sendProposalFeedback: (
    callId: string,
    proposalId: string,
    version: number,
    feedback: string,
  ) => Promise<CallProposal>;
  approveProposal: (callId: string, proposalId: string, version: number) => Promise<CallProposal>;
  denyProposal: (callId: string, proposalId: string, version: number) => Promise<CallProposal>;
}

const VoiceAvailabilityContext = createContext<VoiceAvailabilityValue | null>(null);
const VoiceCaptionsContext = createContext<VoiceCaptionsContextValue | null>(null);
const VoiceStoreContext = createContext<VoiceStoreValue | null>(null);

const EMPTY_CALLS: Call[] = [];
const EMPTY_LINES: CallLine[] = [];
const EMPTY_TIMESTAMPS: Record<string, number> = {};

/** Only for `GET /api/voice` — 404 means older hub without voice routes; 409 means disabled. */
function isVoiceStatusError(err: unknown): boolean {
  return err instanceof ApiError && isDefiniteVoiceUnavailable(err.status);
}

/** For call/project routes — 404 means that call/project was not found, NOT that voice is off. */
function isVoiceDisabledConflict(err: unknown): boolean {
  return err instanceof ApiError && isVoiceRouteDisabledStatus(err.status);
}

export function VoiceStoreProvider({ children }: { children: React.ReactNode }) {
  const {
    api,
    authPhase,
    activeProjectSlug,
    connectionState,
    subscribeHubEvents,
    showToast,
  } = useBridgeStore();

  const [voiceChecked, setVoiceChecked] = useState(false);
  const [voiceEnabled, setVoiceEnabled] = useState(false);
  const [callsById, setCallsById] = useState<Record<string, Call>>({});
  const [linesByCallId, setLinesByCallId] = useState<Record<string, CallLine[]>>({});
  const [captionUpdatedAtByCallId, setCaptionUpdatedAtByCallId] = useState<
    Record<string, Record<string, number>>
  >({});
  const [proposalsByCallId, setProposalsByCallId] = useState<Record<string, CallProposal[]>>({});
  const [loadingCalls, setLoadingCalls] = useState(false);
  const [busyCallId, setBusyCallId] = useState<string | null>(null);

  const [micMode, setMicModeState] = useState<VoiceMicMode>('open');
  const [micMuted, setMicMuted] = useState(false);
  const [pttHeld, setPttHeld] = useState(false);
  // Default open so everyone immediately sees transcription + external service disclosures.
  const [disclosureOpen, setDisclosureOpen] = useState(true);

  const activeProjectRef = useRef(activeProjectSlug);
  activeProjectRef.current = activeProjectSlug;
  const callsByIdRef = useRef(callsById);
  callsByIdRef.current = callsById;
  const voiceEnabledRef = useRef(voiceEnabled);
  voiceEnabledRef.current = voiceEnabled;
  const prevConnectionRef = useRef(connectionState);

  // Track highest contiguous seq fetched over REST separately from live SSE caption seqs.
  const fetchedSeqByCallIdRef = useRef<Record<string, number>>({});
  // Track open CallScreen IDs (even from other projects or already ended) for reconnect refresh.
  const openCallIdsRef = useRef<Set<string>>(new Set());

  const clearLiveCaptionsForCall = useCallback((callId: string) => {
    setLinesByCallId((prev) => {
      const current = prev[callId];
      if (!current || current.every((l) => l.final)) return prev;
      return { ...prev, [callId]: dropNonFinalCaptions(current) };
    });
    setCaptionUpdatedAtByCallId((prev) => {
      if (!(callId in prev)) return prev;
      const next = { ...prev };
      delete next[callId];
      return next;
    });
  }, []);

  const reconcileCaptionsForCall = useCallback((call: Call) => {
    setLinesByCallId((prev) => {
      const current = prev[call.id];
      if (!current || current.every((l) => l.final)) return prev;
      const next = reconcileCallLiveCaptions(current, call);
      if (next.length === current.length) return prev;
      return { ...prev, [call.id]: next };
    });
    if (call.ended_at !== null) {
      setCaptionUpdatedAtByCallId((prev) => {
        if (!(call.id in prev)) return prev;
        const next = { ...prev };
        delete next[call.id];
        return next;
      });
    }
  }, []);

  const storeCall = useCallback(
    (call: Call) => {
      callsByIdRef.current = { ...callsByIdRef.current, [call.id]: call };
      setCallsById((prev) => ({ ...prev, [call.id]: call }));
      reconcileCaptionsForCall(call);
    },
    [reconcileCaptionsForCall],
  );

  const registerOpenCall = useCallback((callId: string) => {
    if (!callId) return () => {};
    openCallIdsRef.current.add(callId);
    return () => {
      openCallIdsRef.current.delete(callId);
    };
  }, []);

  const refreshCalls = useCallback(
    async (projectOverride?: string): Promise<Call[]> => {
      const slug = (projectOverride ?? activeProjectRef.current).trim();
      if (!slug || !voiceEnabledRef.current) return [];
      setLoadingCalls(true);
      try {
        const list = await api.listCalls(slug, 20);
        for (const call of list) {
          reconcileCaptionsForCall(call);
        }
        setCallsById((prev) => {
          const next = { ...prev };
          for (const call of list) {
            next[call.id] = call;
          }
          callsByIdRef.current = next;
          return next;
        });
        return list;
      } catch (err) {
        if (isVoiceDisabledConflict(err)) {
          voiceEnabledRef.current = false;
          setVoiceEnabled(false);
          return [];
        }
        throw err;
      } finally {
        setLoadingCalls(false);
      }
    },
    [api, reconcileCaptionsForCall],
  );

  const refreshCallProposals = useCallback(
    async (callId: string): Promise<CallProposal[]> => {
      const list = await api.listCallProposals(callId);
      setProposalsByCallId((prev) => {
        const current = prev[callId] ?? [];
        const byId = new Map<string, CallProposal>();
        for (const p of current) byId.set(p.id, p);
        const merged = list.map((p) => {
          const seen = byId.get(p.id);
          return seen && seen.version > p.version ? seen : p;
        });
        merged.sort((a, b) => {
          const cmp = b.created_at.localeCompare(a.created_at);
          return cmp !== 0 ? cmp : a.id.localeCompare(b.id);
        });
        return { ...prev, [callId]: merged };
      });
      return list;
    },
    [api],
  );

  const loadCallBundle = useCallback(
    async (
      callId: string,
      opts?: { dropLiveCaptions?: boolean },
    ): Promise<Call | null> => {
      if (!callId) return null;
      try {
        const afterSeq = fetchedSeqByCallIdRef.current[callId] ?? 0;
        const [call, transcriptResult, proposals] = await Promise.all([
          api.getCall(callId),
          fetchTranscriptPages(
            (params) => api.getCallTranscript(callId, params),
            afterSeq,
            TRANSCRIPT_PAGE_LIMIT,
          ),
          api.listCallProposals(callId),
        ]);

        storeCall(call);

        const prevFetched = fetchedSeqByCallIdRef.current[callId] ?? 0;
        if (transcriptResult.fetchedSeq > prevFetched) {
          fetchedSeqByCallIdRef.current[callId] = transcriptResult.fetchedSeq;
        }

        const shouldDropLive = Boolean(opts?.dropLiveCaptions || call.ended_at !== null);
        setLinesByCallId((prev) => {
          const base = shouldDropLive
            ? dropNonFinalCaptions(prev[callId] ?? [])
            : reconcileCallLiveCaptions(prev[callId] ?? [], call);
          return {
            ...prev,
            [callId]: mergeSavedTranscript(base, transcriptResult.lines),
          };
        });
        if (shouldDropLive) {
          setCaptionUpdatedAtByCallId((prev) => {
            if (!(callId in prev)) return prev;
            const next = { ...prev };
            delete next[callId];
            return next;
          });
        }

        setProposalsByCallId((prev) => {
          let next = prev[callId] ?? [];
          for (const p of proposals) {
            next = upsertCallProposal(next, p);
          }
          return { ...prev, [callId]: next };
        });
        return call;
      } catch (err) {
        if (isVoiceDisabledConflict(err)) {
          voiceEnabledRef.current = false;
          setVoiceEnabled(false);
        }
        throw err;
      }
    },
    [api, storeCall],
  );

  const refreshVoice = useCallback(async (): Promise<Call | null> => {
    if (authPhase !== 'authenticated') return null;
    let enabled: boolean;
    try {
      const status = await api.getVoiceStatus();
      enabled = Boolean(status?.enabled);
      voiceEnabledRef.current = enabled;
      setVoiceEnabled(enabled);
      setVoiceChecked(true);
    } catch (err) {
      if (isVoiceStatusError(err)) {
        voiceEnabledRef.current = false;
        setVoiceEnabled(false);
      }
      setVoiceChecked(true);
      return null;
    }
    if (!enabled || !activeProjectRef.current) {
      return null;
    }
    try {
      const list = await api.listCalls(activeProjectRef.current, 20);
      for (const call of list) {
        reconcileCaptionsForCall(call);
      }
      setCallsById((prev) => {
        const next = { ...prev };
        for (const call of list) {
          next[call.id] = call;
        }
        callsByIdRef.current = next;
        return next;
      });
      return getActiveCallForProject(list, activeProjectRef.current);
    } catch (err) {
      if (isVoiceDisabledConflict(err)) {
        voiceEnabledRef.current = false;
        setVoiceEnabled(false);
      }
      return null;
    }
  }, [api, authPhase, reconcileCaptionsForCall]);

  // Reset on sign-out; check availability on sign-in or project switch.
  useEffect(() => {
    if (authPhase !== 'authenticated') {
      fetchedSeqByCallIdRef.current = {};
      openCallIdsRef.current.clear();
      callsByIdRef.current = {};
      voiceEnabledRef.current = false;
      setVoiceChecked(false);
      setVoiceEnabled(false);
      setCallsById({});
      setLinesByCallId({});
      setCaptionUpdatedAtByCallId({});
      setProposalsByCallId({});
      setPttHeld(false);
      return;
    }
    void refreshVoice().then((running) => {
      if (running && !openCallIdsRef.current.has(running.id)) {
        void loadCallBundle(running.id).catch(() => {});
      }
    });
  }, [activeProjectSlug, authPhase, loadCallBundle, refreshVoice]);

  // Subscribe to live call/proposal/caption events without churning BridgeStoreProvider.
  useEffect(() => {
    if (authPhase !== 'authenticated') return undefined;
    const onHubEvent = (event: HubEvent) => {
      if (event.type === 'call_updated') {
        const call = event.data;
        if (!call?.id) return;
        storeCall(call);
        if (call.ended_at !== null) {
          setPttHeld(false);
          clearLiveCaptionsForCall(call.id);
        }
        return;
      }
      if (event.type === 'proposal_updated') {
        const proposal = event.data;
        if (!proposal?.id || !proposal.call_id) return;
        setProposalsByCallId((prev) => ({
          ...prev,
          [proposal.call_id]: upsertCallProposal(prev[proposal.call_id] ?? [], proposal),
        }));
        return;
      }
      if (event.type === 'caption') {
        const line = event.data;
        if (!line?.call_id) return;
        const call = callsByIdRef.current[line.call_id];
        if (!line.final && call) {
          if (call.ended_at !== null) return;
          if (
            line.kind === 'agent' &&
            (call.health?.worker === 'down' || hasAgentLeftCall(call, line.speaker))
          ) {
            return;
          }
        }
        const key = utteranceKey(line);
        const now = Date.now();
        // NOTE: Do NOT advance fetchedSeqByCallIdRef here; live SSE seqs can skip ahead of REST.
        setLinesByCallId((prev) => ({
          ...prev,
          [line.call_id]: mergeCallCaption(prev[line.call_id] ?? [], line),
        }));
        // Only expire quiet human captions on the 15s timer; agent replies emit once until playback ends.
        if (line.final || line.kind === 'human') {
          setCaptionUpdatedAtByCallId((prev) => {
            const callMap = prev[line.call_id];
            if (line.final) {
              if (!callMap || !(key in callMap)) return prev;
              const nextCallMap = { ...callMap };
              delete nextCallMap[key];
              if (Object.keys(nextCallMap).length === 0) {
                const next = { ...prev };
                delete next[line.call_id];
                return next;
              }
              return { ...prev, [line.call_id]: nextCallMap };
            }
            return {
              ...prev,
              [line.call_id]: {
                ...(callMap ?? {}),
                [key]: now,
              },
            };
          });
        }
      }
    };
    return subscribeHubEvents(onHubEvent);
  }, [authPhase, clearLiveCaptionsForCall, storeCall, subscribeHubEvents]);

  // Re-check voice, drop stale live captions, and catch up active + open calls on reconnect.
  useEffect(() => {
    const prev = prevConnectionRef.current;
    prevConnectionRef.current = connectionState;
    if (authPhase === 'authenticated' && connectionState === 'live' && prev !== 'live') {
      setLinesByCallId((linesPrev) => {
        let changed = false;
        const next: Record<string, CallLine[]> = {};
        for (const [id, list] of Object.entries(linesPrev)) {
          const cleaned = dropNonFinalCaptions(list);
          next[id] = cleaned;
          if (cleaned.length !== list.length) changed = true;
        }
        return changed ? next : linesPrev;
      });
      setCaptionUpdatedAtByCallId({});
      void refreshVoice().then((running) => {
        const idsToRefresh = new Set<string>(openCallIdsRef.current);
        if (running?.id) idsToRefresh.add(running.id);
        for (const id of idsToRefresh) {
          void loadCallBundle(id, { dropLiveCaptions: true }).catch(() => {});
        }
      });
    }
  }, [authPhase, connectionState, loadCallBundle, refreshVoice]);

  // Expire orphaned unfinished captions that stopped receiving updates.
  const hasTrackedLiveCaptions = useMemo(
    () => Object.keys(captionUpdatedAtByCallId).length > 0,
    [captionUpdatedAtByCallId],
  );
  useEffect(() => {
    if (!hasTrackedLiveCaptions) return undefined;
    const id = setInterval(() => {
      const now = Date.now();
      setCaptionUpdatedAtByCallId((prev) => {
        let changed = false;
        const next: Record<string, Record<string, number>> = {};
        const staleCallIds: string[] = [];
        for (const [callId, callMap] of Object.entries(prev)) {
          const kept: Record<string, number> = {};
          let callChanged = false;
          for (const [key, seenAt] of Object.entries(callMap)) {
            if (now - seenAt >= CAPTION_STALE_MS) {
              callChanged = true;
              changed = true;
            } else {
              kept[key] = seenAt;
            }
          }
          if (callChanged) staleCallIds.push(callId);
          if (Object.keys(kept).length > 0) {
            next[callId] = kept;
          }
        }
        if (staleCallIds.length > 0) {
          setLinesByCallId((linesPrev) => {
            let linesChanged = false;
            const linesNext = { ...linesPrev };
            for (const callId of staleCallIds) {
              const current = linesPrev[callId];
              if (!current) continue;
              const pruned = pruneStaleLiveCaptions(current, prev[callId] ?? {}, now, CAPTION_STALE_MS);
              if (pruned.length !== current.length) {
                linesNext[callId] = pruned;
                linesChanged = true;
              }
            }
            return linesChanged ? linesNext : linesPrev;
          });
        }
        return changed ? next : prev;
      });
    }, 5_000);
    return () => clearInterval(id);
  }, [hasTrackedLiveCaptions]);

  const setMicMode = useCallback(
    (mode: VoiceMicMode) => {
      setMicModeState(mode);
      setPttHeld(false);
      if (!voiceMediaAdapter.available) {
        showToast(
          mode === 'ptt'
            ? "Push-to-talk preference saved. Audio isn't available in this version yet."
            : "Open mic preference saved. Audio isn't available in this version yet.",
          'info',
        );
      }
    },
    [showToast],
  );

  const toggleMicMuted = useCallback(() => {
    setMicMuted((prev) => {
      const next = !prev;
      if (!voiceMediaAdapter.available) {
        showToast(
          next
            ? "Mic preference muted. Audio isn't available in this version yet."
            : "Mic preference unmuted. Audio isn't available in this version yet.",
          'info',
        );
      }
      return next;
    });
  }, [showToast]);

  const startCall = useCallback(
    async (title = '', projectOverride?: string): Promise<Call> => {
      const slug = (projectOverride ?? activeProjectRef.current).trim();
      if (!slug) throw new Error('Select a project before starting a call');
      setBusyCallId('__starting__');
      try {
        const call = await api.startCall(slug, title.trim());
        storeCall(call);
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, storeCall],
  );

  const joinCall = useCallback(
    async (callId: string): Promise<Call> => {
      setBusyCallId(callId);
      try {
        const res = await api.joinCall(callId);
        // Never keep or log LiveKit tokens until the real media adapter connects with them.
        storeCall(res.call);
        if (!voiceMediaAdapter.available) {
          showToast("Joined call. Audio isn't available in this version yet.", 'info');
        }
        return res.call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, showToast, storeCall],
  );

  const leaveCall = useCallback(
    async (callId: string): Promise<Call> => {
      setBusyCallId(callId);
      try {
        const call = await api.leaveCall(callId);
        storeCall(call);
        setPttHeld(false);
        if (call.ended_at !== null) {
          clearLiveCaptionsForCall(call.id);
        }
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, clearLiveCaptionsForCall, storeCall],
  );

  const endCall = useCallback(
    async (callId: string): Promise<Call> => {
      setBusyCallId(callId);
      try {
        const call = await api.endCall(callId);
        storeCall(call);
        setPttHeld(false);
        clearLiveCaptionsForCall(call.id);
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, clearLiveCaptionsForCall, storeCall],
  );

  const inviteAgent = useCallback(
    async (callId: string, agentId: string): Promise<Call> => {
      const call = await api.inviteCallAgent(callId, agentId);
      storeCall(call);
      return call;
    },
    [api, storeCall],
  );

  const removeAgent = useCallback(
    async (callId: string, agentId: string): Promise<Call> => {
      const call = await api.removeCallAgent(callId, agentId);
      storeCall(call);
      return call;
    },
    [api, storeCall],
  );

  const applyProposalResult = useCallback((callId: string, proposal: CallProposal) => {
    setProposalsByCallId((prev) => ({
      ...prev,
      [callId]: upsertCallProposal(prev[callId] ?? [], proposal),
    }));
    return proposal;
  }, []);

  const handleProposalError = useCallback(
    async (callId: string, err: unknown): Promise<never> => {
      if (err instanceof ApiError && err.status === 409) {
        await refreshCallProposals(callId).catch(() => {});
      }
      throw err;
    },
    [refreshCallProposals],
  );

  const createProposal = useCallback(
    async (callId: string, input: CreateCallProposalInput): Promise<CallProposal> => {
      try {
        const proposal = await api.createCallProposal(callId, input);
        return applyProposalResult(callId, proposal);
      } catch (err) {
        return await handleProposalError(callId, err);
      }
    },
    [api, applyProposalResult, handleProposalError],
  );

  const editProposal = useCallback(
    async (
      callId: string,
      proposalId: string,
      input: EditCallProposalInput,
    ): Promise<CallProposal> => {
      try {
        const proposal = await api.editCallProposal(callId, proposalId, input);
        return applyProposalResult(callId, proposal);
      } catch (err) {
        return await handleProposalError(callId, err);
      }
    },
    [api, applyProposalResult, handleProposalError],
  );

  const sendProposalFeedback = useCallback(
    async (
      callId: string,
      proposalId: string,
      version: number,
      feedback: string,
    ): Promise<CallProposal> => {
      try {
        const proposal = await api.sendCallProposalFeedback(callId, proposalId, {
          version,
          feedback,
        });
        return applyProposalResult(callId, proposal);
      } catch (err) {
        return await handleProposalError(callId, err);
      }
    },
    [api, applyProposalResult, handleProposalError],
  );

  const approveProposal = useCallback(
    async (callId: string, proposalId: string, version: number): Promise<CallProposal> => {
      try {
        const proposal = await api.approveCallProposal(callId, proposalId, version);
        return applyProposalResult(callId, proposal);
      } catch (err) {
        return await handleProposalError(callId, err);
      }
    },
    [api, applyProposalResult, handleProposalError],
  );

  const denyProposal = useCallback(
    async (callId: string, proposalId: string, version: number): Promise<CallProposal> => {
      try {
        const proposal = await api.denyCallProposal(callId, proposalId, version);
        return applyProposalResult(callId, proposal);
      } catch (err) {
        return await handleProposalError(callId, err);
      }
    },
    [api, applyProposalResult, handleProposalError],
  );

  const calls = useMemo(() => {
    const slug = activeProjectSlug.trim().toLowerCase();
    const list = Object.values(callsById).filter(
      (call) => !slug || call.project_slug.toLowerCase() === slug,
    );
    let ordered: Call[] = [];
    for (const call of list) {
      ordered = upsertCall(ordered, call);
    }
    return ordered.length === 0 ? EMPTY_CALLS : ordered;
  }, [activeProjectSlug, callsById]);

  const activeCall = useMemo(
    () => getActiveCallForProject(calls, activeProjectSlug),
    [activeProjectSlug, calls],
  );

  const availabilityValue = useMemo<VoiceAvailabilityValue>(
    () => ({
      voiceChecked,
      voiceEnabled,
      activeCall,
    }),
    [voiceChecked, voiceEnabled, activeCall],
  );

  const captionsValue = useMemo<VoiceCaptionsContextValue>(
    () => ({
      linesByCallId,
      captionUpdatedAtByCallId,
    }),
    [linesByCallId, captionUpdatedAtByCallId],
  );

  const value = useMemo<VoiceStoreValue>(
    () => ({
      voiceChecked,
      voiceEnabled,
      calls,
      activeCall,
      callsById,
      proposalsByCallId,
      loadingCalls,
      busyCallId,
      mediaAvailable: voiceMediaAdapter.available,
      mediaUnavailableReason: voiceMediaAdapter.unavailableReason,
      micMode,
      micMuted,
      pttHeld,
      disclosureOpen,
      setMicMode,
      toggleMicMuted,
      setPttHeld,
      setDisclosureOpen,
      registerOpenCall,
      refreshVoice,
      refreshCalls,
      loadCallBundle,
      refreshCallProposals,
      startCall,
      joinCall,
      leaveCall,
      endCall,
      inviteAgent,
      removeAgent,
      createProposal,
      editProposal,
      sendProposalFeedback,
      approveProposal,
      denyProposal,
    }),
    [
      voiceChecked,
      voiceEnabled,
      calls,
      activeCall,
      callsById,
      proposalsByCallId,
      loadingCalls,
      busyCallId,
      micMode,
      micMuted,
      pttHeld,
      disclosureOpen,
      setMicMode,
      toggleMicMuted,
      registerOpenCall,
      refreshVoice,
      refreshCalls,
      loadCallBundle,
      refreshCallProposals,
      startCall,
      joinCall,
      leaveCall,
      endCall,
      inviteAgent,
      removeAgent,
      createProposal,
      editProposal,
      sendProposalFeedback,
      approveProposal,
      denyProposal,
    ],
  );

  return (
    <VoiceAvailabilityContext.Provider value={availabilityValue}>
      <VoiceCaptionsContext.Provider value={captionsValue}>
        <VoiceStoreContext.Provider value={value}>{children}</VoiceStoreContext.Provider>
      </VoiceCaptionsContext.Provider>
    </VoiceAvailabilityContext.Provider>
  );
}

export function useVoiceAvailability(): VoiceAvailabilityValue {
  const ctx = useContext(VoiceAvailabilityContext);
  if (!ctx) {
    throw new Error('useVoiceAvailability must be used inside VoiceStoreProvider');
  }
  return ctx;
}

export function useOptionalVoiceAvailability(): VoiceAvailabilityValue | null {
  return useContext(VoiceAvailabilityContext);
}

export function useVoiceCaptions(callId: string | null | undefined): VoiceCaptionsValue {
  const ctx = useContext(VoiceCaptionsContext);
  if (!ctx) {
    throw new Error('useVoiceCaptions must be used inside VoiceStoreProvider');
  }
  return useMemo(() => {
    if (!callId) {
      return { lines: EMPTY_LINES, updatedAtByKey: EMPTY_TIMESTAMPS };
    }
    return {
      lines: ctx.linesByCallId[callId] ?? EMPTY_LINES,
      updatedAtByKey: ctx.captionUpdatedAtByCallId[callId] ?? EMPTY_TIMESTAMPS,
    };
  }, [callId, ctx.captionUpdatedAtByCallId, ctx.linesByCallId]);
}

export function useVoiceStore(): VoiceStoreValue {
  const ctx = useContext(VoiceStoreContext);
  if (!ctx) {
    throw new Error('useVoiceStore must be used inside VoiceStoreProvider');
  }
  return ctx;
}

export function useOptionalVoiceStore(): VoiceStoreValue | null {
  return useContext(VoiceStoreContext);
}

/**
 * Lightweight 1-second clock tick for elapsed call durations, active only when `running` is true.
 */
export function useCallNowTick(running: boolean): number {
  const [nowMs, setNowMs] = useState(() => Date.now());
  useEffect(() => {
    if (!running) return undefined;
    setNowMs(Date.now());
    const id = setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => clearInterval(id);
  }, [running]);
  return nowMs;
}
