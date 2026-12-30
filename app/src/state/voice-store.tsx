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
  getActiveCallForProject,
  lastTranscriptSeq,
  mergeCallCaption,
  mergeSavedTranscript,
  upsertCall,
  upsertCallProposal,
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

export interface VoiceStoreValue {
  voiceChecked: boolean;
  voiceEnabled: boolean;
  calls: Call[];
  activeCall: Call | null;
  callsById: Record<string, Call>;
  linesByCallId: Record<string, CallLine[]>;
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
  refreshVoice: () => Promise<void>;
  refreshCalls: (projectSlug?: string) => Promise<Call[]>;
  loadCallBundle: (callId: string) => Promise<Call | null>;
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

const VoiceStoreContext = createContext<VoiceStoreValue | null>(null);

const EMPTY_CALLS: Call[] = [];

function isVoiceUnavailableError(err: unknown): boolean {
  return err instanceof ApiError && (err.status === 404 || err.status === 409);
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
  const linesRef = useRef(linesByCallId);
  linesRef.current = linesByCallId;
  const callsByIdRef = useRef(callsById);
  callsByIdRef.current = callsById;
  const voiceEnabledRef = useRef(voiceEnabled);
  voiceEnabledRef.current = voiceEnabled;
  const prevConnectionRef = useRef(connectionState);

  const storeCall = useCallback((call: Call) => {
    setCallsById((prev) => ({ ...prev, [call.id]: call }));
  }, []);

  const refreshCalls = useCallback(
    async (projectOverride?: string): Promise<Call[]> => {
      const slug = (projectOverride ?? activeProjectRef.current).trim();
      if (!slug || !voiceEnabledRef.current) return [];
      setLoadingCalls(true);
      try {
        const list = await api.listCalls(slug, 20);
        setCallsById((prev) => {
          const next = { ...prev };
          for (const call of list) {
            next[call.id] = call;
          }
          return next;
        });
        return list;
      } catch (err) {
        if (isVoiceUnavailableError(err)) {
          setVoiceEnabled(false);
          return [];
        }
        throw err;
      } finally {
        setLoadingCalls(false);
      }
    },
    [api],
  );

  const refreshCallProposals = useCallback(
    async (callId: string): Promise<CallProposal[]> => {
      const list = await api.listCallProposals(callId);
      setProposalsByCallId((prev) => {
        let current = prev[callId] ?? [];
        for (const p of list) {
          current = upsertCallProposal(current, p);
        }
        // Replace if server returned authoritative list so deleted/unknown entries can't linger.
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
    async (callId: string): Promise<Call | null> => {
      if (!callId) return null;
      try {
        const existingLines = linesRef.current[callId] ?? [];
        const afterSeq = lastTranscriptSeq(existingLines);
        const [call, savedLines, proposals] = await Promise.all([
          api.getCall(callId),
          api.getCallTranscript(callId, { after: afterSeq > 0 ? afterSeq : undefined, limit: 500 }),
          api.listCallProposals(callId),
        ]);
        storeCall(call);
        setLinesByCallId((prev) => ({
          ...prev,
          [callId]: mergeSavedTranscript(prev[callId] ?? [], savedLines),
        }));
        setProposalsByCallId((prev) => {
          let next = prev[callId] ?? [];
          for (const p of proposals) {
            next = upsertCallProposal(next, p);
          }
          return { ...prev, [callId]: next };
        });
        return call;
      } catch (err) {
        if (err instanceof ApiError && err.status === 409) {
          setVoiceEnabled(false);
        }
        throw err;
      }
    },
    [api, storeCall],
  );

  const refreshVoice = useCallback(async () => {
    if (authPhase !== 'authenticated') return;
    try {
      const status = await api.getVoiceStatus();
      const enabled = Boolean(status?.enabled);
      voiceEnabledRef.current = enabled;
      setVoiceEnabled(enabled);
      setVoiceChecked(true);
      if (enabled && activeProjectRef.current) {
        const list = await api.listCalls(activeProjectRef.current, 20);
        setCallsById((prev) => {
          const next = { ...prev };
          for (const call of list) {
            next[call.id] = call;
          }
          return next;
        });
        const running = getActiveCallForProject(list, activeProjectRef.current);
        if (running) {
          void loadCallBundle(running.id).catch(() => {});
        }
      }
    } catch (err) {
      voiceEnabledRef.current = false;
      setVoiceEnabled(false);
      setVoiceChecked(true);
      if (!isVoiceUnavailableError(err)) {
        // Leave silent on non-voice failures during boot so we never spam unrelated sessions.
      }
    }
  }, [api, authPhase, loadCallBundle]);

  // Reset on sign-out; check availability on sign-in or project switch.
  useEffect(() => {
    if (authPhase !== 'authenticated') {
      setVoiceChecked(false);
      setVoiceEnabled(false);
      setCallsById({});
      setLinesByCallId({});
      setProposalsByCallId({});
      setPttHeld(false);
      return;
    }
    void refreshVoice();
  }, [activeProjectSlug, authPhase, refreshVoice]);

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
        setLinesByCallId((prev) => ({
          ...prev,
          [line.call_id]: mergeCallCaption(prev[line.call_id] ?? [], line),
        }));
      }
    };
    return subscribeHubEvents(onHubEvent);
  }, [authPhase, storeCall, subscribeHubEvents]);

  // Reconcile calls and catch up missed transcript lines after an SSE reconnect.
  useEffect(() => {
    const prev = prevConnectionRef.current;
    prevConnectionRef.current = connectionState;
    if (
      authPhase === 'authenticated' &&
      voiceEnabled &&
      connectionState === 'live' &&
      prev !== 'live'
    ) {
      void refreshCalls().catch(() => {});
      const running = getActiveCallForProject(
        Object.values(callsByIdRef.current),
        activeProjectRef.current,
      );
      if (running) {
        void loadCallBundle(running.id).catch(() => {});
      }
    }
  }, [authPhase, connectionState, loadCallBundle, refreshCalls, voiceEnabled]);

  const setMicMode = useCallback((mode: VoiceMicMode) => {
    setMicModeState(mode);
    setPttHeld(false);
    if (!voiceMediaAdapter.available) {
      showToast(
        mode === 'ptt'
          ? 'Push-to-talk preference saved (live audio awaits livekit-client)'
          : 'Open mic preference saved (live audio awaits livekit-client)',
        'info',
      );
    }
  }, [showToast]);

  const toggleMicMuted = useCallback(() => {
    setMicMuted((prev) => {
      const next = !prev;
      if (!voiceMediaAdapter.available) {
        showToast(
          next
            ? 'Mic preference muted (live audio awaits livekit-client)'
            : 'Mic preference unmuted (live audio awaits livekit-client)',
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
          showToast(
            'Joined call on hub — audio waits on livekit-client',
            'info',
          );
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
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, storeCall],
  );

  const endCall = useCallback(
    async (callId: string): Promise<Call> => {
      setBusyCallId(callId);
      try {
        const call = await api.endCall(callId);
        storeCall(call);
        setPttHeld(false);
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, storeCall],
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

  const value = useMemo<VoiceStoreValue>(
    () => ({
      voiceChecked,
      voiceEnabled,
      calls,
      activeCall,
      callsById,
      linesByCallId,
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
      linesByCallId,
      proposalsByCallId,
      loadingCalls,
      busyCallId,
      micMode,
      micMuted,
      pttHeld,
      disclosureOpen,
      setMicMode,
      toggleMicMuted,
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

  return <VoiceStoreContext.Provider value={value}>{children}</VoiceStoreContext.Provider>;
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
