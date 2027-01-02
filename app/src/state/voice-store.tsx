import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';

import { AppState, Platform } from 'react-native';

import { ApiError } from '@/lib/api';
import {
  CAPTION_STALE_MS,
  DEFAULT_AUDIO_CAPTURE_OPTIONS,
  NATIVE_VOICE_ACTIVE_POLL_MS,
  NATIVE_VOICE_IDLE_POLL_MS,
  TRANSCRIPT_PAGE_LIMIT,
  beginAudioAttempt,
  cancelAudioAttempt,
  collectNativePollCallIds,
  dropNonFinalCaptions,
  fetchTranscriptPages,
  getActiveCallForProject,
  isAudioAttemptCurrent,
  isCallParticipantPresent,
  isCallRouteVoiceDisabled,
  isTypingOrInteractivePttTarget,
  isVoiceStatusRouteDisabled,
  mergeCallCaption,
  mergeSavedTranscript,
  pruneStaleLiveCaptions,
  reconcileLiveCaptionsWithCall,
  resolveCallBarCall,
  shouldEnableMicrophone,
  upsertCall,
  upsertCallProposal,
  utteranceKey,
  type AudioAttemptState,
  type VoiceIdentity,
  type CallImage,
} from '@/lib/voice';
import { shouldApplyCallSnapshot } from '@/lib/voice-hands';
import {
  voiceMediaAdapter,
  type VoiceMediaSessionState,
  type VoiceMicMode,
} from '@/lib/voice-media';
import { useBridgeStore } from '@/state/bridge-store';
import type {
  Call,
  CallLine,
  CallProposal,
  CallTicket,
  CreateCallProposalInput,
  EditCallProposalInput,
  HubEvent,
} from '@/types/bridge';

export interface VoiceAvailabilityValue {
  voiceChecked: boolean;
  voiceEnabled: boolean;
  activeCall: Call | null;
  barCall: Call | null;
}

export interface VoiceCaptionsValue {
  lines: CallLine[];
  updatedAtByKey: Record<string, number>;
  activeAudioSpeakers: VoiceIdentity[];
}

interface VoiceCaptionsContextValue {
  linesByCallId: Record<string, CallLine[]>;
  captionUpdatedAtByCallId: Record<string, Record<string, number>>;
  audioCallId: string | null;
  activeAudioSpeakers: VoiceIdentity[];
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
  audioCallId: string | null;
  audioConnected: boolean;
  audioConnecting: boolean;
  audioReconnecting: boolean;
  audioMuted: boolean;
  audioMicStarting: boolean;
  audioCanPlayback: boolean;
  audioError: string | null;
  barCall: Call | null;
  micMode: VoiceMicMode;
  micMuted: boolean;
  pttHeld: boolean;
  disclosureOpen: boolean;
  setMicMode: (mode: VoiceMicMode) => void;
  toggleMicMuted: () => void;
  setPttHeld: (held: boolean) => void;
  setDisclosureOpen: (open: boolean) => void;
  connectAudio: (callId: string) => Promise<void>;
  disconnectAudio: () => Promise<void>;
  resumeAudioPlayback: () => Promise<boolean>;
  retryMicrophone: () => Promise<void>;
  clearAudioError: () => void;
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
  /** Lets a call's agents post and file tasks, or returns them to reading. Hub owner only. */
  setCallActions: (callId: string, enabled: boolean) => Promise<Call>;
  inviteAgent: (callId: string, agentId: string) => Promise<Call>;
  removeAgent: (callId: string, agentId: string) => Promise<Call>;
  /** Gives an agent the floor, or asks it for an answer. */
  callOnAgent: (callId: string, agentId: string) => Promise<Call>;
  dismissHand: (callId: string, agentId: string) => Promise<Call>;
  /** Cuts off the agent that is speaking. */
  interruptCall: (callId: string) => Promise<Call>;
  /** Uploads an image and adds it to the running call's transcript. */
  shareScreenshot: (call: Call, image: CallImage) => Promise<CallLine>;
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
const EMPTY_SPEAKERS: VoiceIdentity[] = [];

function isVoiceStatusOffError(err: unknown): boolean {
  return err instanceof ApiError && isVoiceStatusRouteDisabled(err.status);
}

function isCallRouteOffError(err: unknown): boolean {
  return err instanceof ApiError && isCallRouteVoiceDisabled(err.status);
}

export function VoiceStoreProvider({ children }: { children: React.ReactNode }) {
  const {
    api,
    authPhase,
    activeProjectSlug,
    caller,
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
  const [pttHeld, setPttHeldState] = useState(false);
  // Default open so everyone immediately sees transcription + external service disclosures.
  const [disclosureOpen, setDisclosureOpen] = useState(true);

  const [audioCallId, setAudioCallId] = useState<string | null>(null);
  const [audioMicStarting, setAudioMicStarting] = useState(false);
  const [audioStatus, setAudioStatus] = useState<
    Omit<VoiceMediaSessionState, 'activeSpeakers' | 'speaking'>
  >(() => {
    const initial = voiceMediaAdapter.getState();
    return {
      connected: initial.connected,
      connecting: initial.connecting,
      reconnecting: initial.reconnecting,
      muted: initial.muted,
      canPlaybackAudio: initial.canPlaybackAudio,
      error: initial.error,
      lastDisconnectKind: initial.lastDisconnectKind,
    };
  });
  const [activeAudioSpeakers, setActiveAudioSpeakers] = useState<VoiceIdentity[]>(
    EMPTY_SPEAKERS,
  );

  const authPhaseRef = useRef(authPhase);
  authPhaseRef.current = authPhase;
  const activeProjectRef = useRef(activeProjectSlug);
  activeProjectRef.current = activeProjectSlug;
  const callerHandleRef = useRef(caller?.agent_id ?? '');
  callerHandleRef.current = caller?.agent_id ?? '';
  const voiceEnabledRef = useRef(voiceEnabled);
  voiceEnabledRef.current = voiceEnabled;
  const prevConnectionRef = useRef(connectionState);

  const micModeRef = useRef<VoiceMicMode>(micMode);
  micModeRef.current = micMode;
  const micMutedRef = useRef(micMuted);
  micMutedRef.current = micMuted;
  const pttHeldRef = useRef(pttHeld);
  pttHeldRef.current = pttHeld;
  const audioCallIdRef = useRef<string | null>(audioCallId);
  audioCallIdRef.current = audioCallId;
  const audioAttemptRef = useRef<AudioAttemptState>({ seq: 0, callId: null });
  const initialMicSyncDoneRef = useRef(false);
  const micStartingCountRef = useRef(0);
  const mediaConnectedRef = useRef(audioStatus.connected);
  mediaConnectedRef.current = audioStatus.connected;
  const mediaConnectingRef = useRef(audioStatus.connecting);
  mediaConnectingRef.current = audioStatus.connecting;

  // Track highest contiguous seq fetched over REST separately from live SSE caption seqs.
  const fetchedSeqByCallIdRef = useRef<Record<string, number>>({});
  // Per-call monotonic count of SSE `call_updated` events; guards against stale HTTP responses.
  const callSseEpochRef = useRef<Map<string, number>>(new Map());
  // Track open CallScreen IDs (even from other projects or already ended) for reconnect refresh.
  const openCallIdsRef = useRef<Set<string>>(new Set());
  const [openCallVersion, setOpenCallVersion] = useState(0);
  const callsByIdRef = useRef(callsById);
  callsByIdRef.current = callsById;
  const activeCallIdRef = useRef<string | null>(null);

  const setPttHeldDirect = useCallback((held: boolean) => {
    pttHeldRef.current = held;
    setPttHeldState(held);
  }, []);

  const setMicMutedDirect = useCallback((muted: boolean) => {
    micMutedRef.current = muted;
    setMicMuted(muted);
  }, []);

  const runWithMicStarting = useCallback(async <T,>(fn: () => Promise<T>): Promise<T> => {
    micStartingCountRef.current += 1;
    setAudioMicStarting(true);
    try {
      return await fn();
    } finally {
      micStartingCountRef.current = Math.max(0, micStartingCountRef.current - 1);
      if (micStartingCountRef.current === 0) {
        setAudioMicStarting(false);
      }
    }
  }, []);

  const disconnectAudio = useCallback(async () => {
    audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current).state;
    initialMicSyncDoneRef.current = false;
    micStartingCountRef.current = 0;
    setAudioMicStarting(false);
    mediaConnectingRef.current = false;
    audioCallIdRef.current = null;
    setAudioCallId(null);
    setPttHeldDirect(false);
    setActiveAudioSpeakers(EMPTY_SPEAKERS);
    await voiceMediaAdapter.disconnect();
  }, [setPttHeldDirect]);

  const applyMicDesiredState = useCallback(
    async (opts?: { notifyOnError?: boolean }): Promise<boolean> => {
      if (!voiceMediaAdapter.available || !mediaConnectedRef.current) return false;
      const desired = shouldEnableMicrophone({
        connected: true,
        micMode: micModeRef.current,
        micMuted: micMutedRef.current,
        pttHeld: pttHeldRef.current,
      });
      try {
        const enabled = desired
          ? await runWithMicStarting(() =>
              voiceMediaAdapter.setMicrophoneEnabled(true, DEFAULT_AUDIO_CAPTURE_OPTIONS),
            )
          : await voiceMediaAdapter.setMicrophoneEnabled(false, DEFAULT_AUDIO_CAPTURE_OPTIONS);
        return enabled;
      } catch (err) {
        const message =
          err instanceof Error
            ? err.message
            : 'Could not enable microphone. You can still listen to the call.';
        if (micModeRef.current === 'ptt') {
          setPttHeldDirect(false);
        } else if (desired) {
          setMicMutedDirect(true);
        }
        if (opts?.notifyOnError !== false) {
          showToast(message, 'warning');
        }
        return false;
      }
    },
    [runWithMicStarting, setMicMutedDirect, setPttHeldDirect, showToast],
  );

  const connectWithTicket = useCallback(
    async (callId: string, ticket: CallTicket, attempt: number): Promise<void> => {
      if (!voiceMediaAdapter.available) return;
      if (!isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId)) return;

      initialMicSyncDoneRef.current = false;
      mediaConnectingRef.current = true;
      audioCallIdRef.current = callId;
      setAudioCallId(callId);
      setPttHeldDirect(false);
      setActiveAudioSpeakers(EMPTY_SPEAKERS);

      try {
        await voiceMediaAdapter.connect(ticket, DEFAULT_AUDIO_CAPTURE_OPTIONS);
      } catch (err) {
        if (!isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId)) return;
        mediaConnectingRef.current = false;
        initialMicSyncDoneRef.current = false;
        audioCallIdRef.current = null;
        setAudioCallId(null);
        audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current, callId).state;
        const message =
          err instanceof Error
            ? err.message
            : 'Could not connect call audio. Check that LiveKit is running and reachable.';
        showToast(message, 'danger');
        return;
      }

      if (
        !isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId) ||
        audioCallIdRef.current !== callId ||
        !voiceMediaAdapter.getState().connected
      ) {
        return;
      }

      const wantMic = shouldEnableMicrophone({
        connected: true,
        micMode: micModeRef.current,
        micMuted: micMutedRef.current,
        pttHeld: pttHeldRef.current,
      });
      if (!wantMic) {
        await voiceMediaAdapter
          .setMicrophoneEnabled(false, DEFAULT_AUDIO_CAPTURE_OPTIONS)
          .catch(() => {});
        if (isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId)) {
          initialMicSyncDoneRef.current = true;
        }
        return;
      }

      try {
        await runWithMicStarting(() =>
          voiceMediaAdapter.setMicrophoneEnabled(true, DEFAULT_AUDIO_CAPTURE_OPTIONS),
        );
      } catch (err) {
        if (!isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId)) return;
        if (micModeRef.current === 'ptt') {
          setPttHeldDirect(false);
        } else {
          setMicMutedDirect(true);
        }
        const message =
          err instanceof Error
            ? err.message
            : 'Microphone permission was denied. You can still listen to the call.';
        showToast(message, 'warning');
      } finally {
        if (isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId)) {
          initialMicSyncDoneRef.current = true;
        }
      }
    },
    [runWithMicStarting, setMicMutedDirect, setPttHeldDirect, showToast],
  );

  // Subscribe to the LiveKit media adapter once (no-op when this build has no audio).
  useEffect(() => {
    if (!voiceMediaAdapter.available) return undefined;
    let prevConnected = voiceMediaAdapter.getState().connected;
    const unsubscribe = voiceMediaAdapter.subscribe((next) => {
      const wasConnected = prevConnected;
      prevConnected = next.connected;
      mediaConnectedRef.current = next.connected;
      mediaConnectingRef.current = next.connecting;

      setAudioStatus((prev) => {
        if (
          prev.connected === next.connected &&
          prev.connecting === next.connecting &&
          prev.reconnecting === next.reconnecting &&
          prev.muted === next.muted &&
          prev.canPlaybackAudio === next.canPlaybackAudio &&
          prev.error === next.error &&
          prev.lastDisconnectKind === next.lastDisconnectKind
        ) {
          return prev;
        }
        return {
          connected: next.connected,
          connecting: next.connecting,
          reconnecting: next.reconnecting,
          muted: next.muted,
          canPlaybackAudio: next.canPlaybackAudio,
          error: next.error,
          lastDisconnectKind: next.lastDisconnectKind,
        };
      });

      setActiveAudioSpeakers((prev) => {
        if (prev.length === 0 && next.activeSpeakers.length === 0) return prev;
        if (
          prev.length === next.activeSpeakers.length &&
          prev.every(
            (s, i) =>
              s.kind === next.activeSpeakers[i].kind &&
              s.handle === next.activeSpeakers[i].handle,
          )
        ) {
          return prev;
        }
        return next.activeSpeakers.length === 0 ? EMPTY_SPEAKERS : next.activeSpeakers;
      });

      if (
        next.connected &&
        initialMicSyncDoneRef.current &&
        micModeRef.current === 'open'
      ) {
        micMutedRef.current = next.muted;
        setMicMuted((prev) => (prev === next.muted ? prev : next.muted));
      }

      if (!next.connected && !next.connecting) {
        initialMicSyncDoneRef.current = false;
        micStartingCountRef.current = 0;
        setAudioMicStarting(false);
        audioCallIdRef.current = null;
        setAudioCallId((prev) => (prev === null ? prev : null));
        setPttHeldDirect(false);
        if (
          wasConnected &&
          next.lastDisconnectKind &&
          next.lastDisconnectKind !== 'client_initiated' &&
          next.error
        ) {
          showToast(next.error, 'warning');
        }
      }
    });
    return () => {
      unsubscribe();
      audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current).state;
      micStartingCountRef.current = 0;
      mediaConnectingRef.current = false;
      audioCallIdRef.current = null;
      void voiceMediaAdapter.disconnect();
    };
  }, [setPttHeldDirect, showToast]);

  const reconcileCaptionsForCall = useCallback((call: Call) => {
    setLinesByCallId((prev) => {
      const current = prev[call.id];
      if (!current || current.length === 0) return prev;
      const next = reconcileLiveCaptionsWithCall(current, call);
      return next.length === current.length ? prev : { ...prev, [call.id]: next };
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
      setCallsById((prev) => {
        const existing = prev[call.id];
        if (existing && JSON.stringify(existing) === JSON.stringify(call)) {
          return prev;
        }
        return { ...prev, [call.id]: call };
      });
      reconcileCaptionsForCall(call);
    },
    [reconcileCaptionsForCall],
  );

  const reconcileAudioWithCall = useCallback(
    (call: Call) => {
      const matchesActiveAudio = audioCallIdRef.current === call.id;
      const matchesPendingAttempt = audioAttemptRef.current.callId === call.id;
      if (call.ended_at !== null) {
        if (matchesActiveAudio) {
          setPttHeldDirect(false);
          void disconnectAudio();
        } else if (matchesPendingAttempt) {
          audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current, call.id).state;
        }
      } else if (
        matchesActiveAudio &&
        (mediaConnectedRef.current || mediaConnectingRef.current) &&
        callerHandleRef.current &&
        !isCallParticipantPresent(call, callerHandleRef.current, 'human')
      ) {
        void disconnectAudio();
      }
    },
    [disconnectAudio, setPttHeldDirect],
  );

  const storeCallIfFresh = useCallback(
    (call: Call, sseEpochBefore: number, opts?: { bumpEpoch?: boolean }): boolean => {
      const currentEpoch = callSseEpochRef.current.get(call.id) ?? 0;
      if (!shouldApplyCallSnapshot(sseEpochBefore, currentEpoch)) return false;
      if (opts?.bumpEpoch) {
        callSseEpochRef.current.set(call.id, currentEpoch + 1);
      }
      storeCall(call);
      return true;
    },
    [storeCall],
  );

  const registerOpenCall = useCallback((callId: string) => {
    if (!callId) return () => {};
    openCallIdsRef.current.add(callId);
    setOpenCallVersion((v) => v + 1);
    return () => {
      openCallIdsRef.current.delete(callId);
      setOpenCallVersion((v) => v + 1);
    };
  }, []);

  const refreshCalls = useCallback(
    async (projectOverride?: string, opts?: { silent?: boolean }): Promise<Call[]> => {
      const slug = (projectOverride ?? activeProjectRef.current).trim();
      if (!slug || !voiceEnabledRef.current) return [];
      const silent = Boolean(opts?.silent);
      if (!silent) setLoadingCalls(true);
      try {
        const sseEpochsBefore = new Map(callSseEpochRef.current);
        const list = await api.listCalls(slug, 20);
        if (authPhaseRef.current !== 'authenticated') return [];
        setCallsById((prev) => {
          let changed = false;
          const next = { ...prev };
          for (const call of list) {
            const before = sseEpochsBefore.get(call.id) ?? 0;
            const current = callSseEpochRef.current.get(call.id) ?? 0;
            if (shouldApplyCallSnapshot(before, current)) {
              const existing = prev[call.id];
              if (!existing || JSON.stringify(existing) !== JSON.stringify(call)) {
                next[call.id] = call;
                changed = true;
              }
            }
          }
          return changed ? next : prev;
        });
        return list;
      } catch (err) {
        if (isCallRouteOffError(err)) {
          voiceEnabledRef.current = false;
          setVoiceEnabled(false);
          return [];
        }
        throw err;
      } finally {
        if (!silent) setLoadingCalls(false);
      }
    },
    [api],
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
        const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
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
        if (authPhaseRef.current !== 'authenticated') return null;

        if (storeCallIfFresh(call, sseEpochBefore)) {
          reconcileAudioWithCall(call);
        }

        const prevFetched = fetchedSeqByCallIdRef.current[callId] ?? 0;
        if (transcriptResult.fetchedSeq > prevFetched) {
          fetchedSeqByCallIdRef.current[callId] = transcriptResult.fetchedSeq;
        }

        const shouldDropLive = Boolean(opts?.dropLiveCaptions || call.ended_at !== null);
        setLinesByCallId((prev) => {
          const raw = prev[callId] ?? [];
          const base = shouldDropLive
            ? dropNonFinalCaptions(raw)
            : reconcileLiveCaptionsWithCall(raw, call);
          if (transcriptResult.lines.length === 0 && base.length === raw.length && callId in prev) {
            return prev;
          }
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
          const current = prev[callId] ?? [];
          if (proposals.length === 0 && current.length === 0 && callId in prev) {
            return prev;
          }
          let next = current;
          for (const p of proposals) {
            next = upsertCallProposal(next, p);
          }
          if (JSON.stringify(next) === JSON.stringify(current) && callId in prev) {
            return prev;
          }
          return { ...prev, [callId]: next };
        });
        return call;
      } catch (err) {
        if (isCallRouteOffError(err)) {
          voiceEnabledRef.current = false;
          setVoiceEnabled(false);
        }
        throw err;
      }
    },
    [api, reconcileAudioWithCall, storeCallIfFresh],
  );

  const refreshVoice = useCallback(async (): Promise<Call | null> => {
    if (authPhase !== 'authenticated') return null;
    let enabled = voiceEnabledRef.current;
    try {
      const status = await api.getVoiceStatus();
      enabled = Boolean(status?.enabled);
      voiceEnabledRef.current = enabled;
      setVoiceEnabled(enabled);
      setVoiceChecked(true);
    } catch (err) {
      if (isVoiceStatusOffError(err)) {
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
      const sseEpochsBefore = new Map(callSseEpochRef.current);
      const list = await api.listCalls(activeProjectRef.current, 20);
      setCallsById((prev) => {
        const next = { ...prev };
        for (const call of list) {
          const before = sseEpochsBefore.get(call.id) ?? 0;
          const current = callSseEpochRef.current.get(call.id) ?? 0;
          if (shouldApplyCallSnapshot(before, current)) {
            next[call.id] = call;
          }
        }
        return next;
      });
      return getActiveCallForProject(list, activeProjectRef.current);
    } catch (err) {
      if (isCallRouteOffError(err)) {
        voiceEnabledRef.current = false;
        setVoiceEnabled(false);
      }
      return null;
    }
  }, [api, authPhase]);

  // Reset on sign-out; check availability on sign-in or project switch.
  useEffect(() => {
    if (authPhase !== 'authenticated') {
      void disconnectAudio();
      fetchedSeqByCallIdRef.current = {};
      callSseEpochRef.current.clear();
      openCallIdsRef.current.clear();
      voiceEnabledRef.current = false;
      setVoiceChecked(false);
      setVoiceEnabled(false);
      setCallsById({});
      setLinesByCallId({});
      setCaptionUpdatedAtByCallId({});
      setProposalsByCallId({});
      setPttHeldDirect(false);
      return;
    }
    void refreshVoice().then((running) => {
      if (running && !openCallIdsRef.current.has(running.id)) {
        void loadCallBundle(running.id).catch(() => {});
      }
    });
  }, [activeProjectSlug, authPhase, disconnectAudio, loadCallBundle, refreshVoice, setPttHeldDirect]);

  // Subscribe to live call/proposal/caption events without churning BridgeStoreProvider.
  useEffect(() => {
    if (authPhase !== 'authenticated') return undefined;
    const onHubEvent = (event: HubEvent) => {
      if (event.type === 'call_updated') {
        const call = event.data;
        if (!call?.id) return;
        callSseEpochRef.current.set(call.id, (callSseEpochRef.current.get(call.id) ?? 0) + 1);
        storeCall(call);
        reconcileAudioWithCall(call);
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
        const key = utteranceKey(line);
        const now = Date.now();
        // NOTE: Do NOT advance fetchedSeqByCallIdRef here; live SSE seqs can skip ahead of REST.
        setLinesByCallId((prev) => ({
          ...prev,
          [line.call_id]: mergeCallCaption(prev[line.call_id] ?? [], line),
        }));
        // Only track staleness timestamps for unfinished human captions; agent replies
        // receive a single caption at speech start and clear on final/end/leave/worker-down/reconnect.
        if (line.kind === 'human') {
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
  }, [authPhase, reconcileAudioWithCall, storeCall, subscribeHubEvents]);

  // Re-check voice and catch up active + open calls (including other projects or ended calls) on reconnect.
  useEffect(() => {
    const prev = prevConnectionRef.current;
    prevConnectionRef.current = connectionState;
    if (authPhase === 'authenticated' && connectionState === 'live' && prev !== 'live') {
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
      micModeRef.current = mode;
      setMicModeState(mode);
      setPttHeldDirect(false);
      if (!voiceMediaAdapter.available) {
        showToast(
          mode === 'ptt'
            ? "Push-to-talk preference saved. Audio isn't available in this version yet."
            : "Open mic preference saved. Audio isn't available in this version yet.",
          'info',
        );
        return;
      }
      if (mediaConnectedRef.current) {
        void applyMicDesiredState({ notifyOnError: true });
      }
    },
    [applyMicDesiredState, setPttHeldDirect, showToast],
  );

  const toggleMicMuted = useCallback(() => {
    const next = !micMutedRef.current;
    if (!voiceMediaAdapter.available) {
      setMicMutedDirect(next);
      showToast(
        next
          ? "Mic preference muted. Audio isn't available in this version yet."
          : "Mic preference unmuted. Audio isn't available in this version yet.",
        'info',
      );
      return;
    }

    if (!mediaConnectedRef.current || micModeRef.current === 'ptt') {
      setMicMutedDirect(next);
      return;
    }

    if (next) {
      // Mute immediately for snappy feedback while disabling the LiveKit mic track.
      setMicMutedDirect(true);
      void voiceMediaAdapter
        .setMicrophoneEnabled(false, DEFAULT_AUDIO_CAPTURE_OPTIONS)
        .catch(() => {});
      return;
    }

    // Only show unmuted once LiveKit actually enables the microphone track.
    void runWithMicStarting(() =>
      voiceMediaAdapter.setMicrophoneEnabled(true, DEFAULT_AUDIO_CAPTURE_OPTIONS),
    )
      .then((enabled) => {
        if (enabled) {
          setMicMutedDirect(false);
        }
      })
      .catch((err) => {
        setMicMutedDirect(true);
        showToast(
          err instanceof Error
            ? err.message
            : 'Could not enable microphone. You can still listen to the call.',
          'warning',
        );
      });
  }, [runWithMicStarting, setMicMutedDirect, showToast]);

  const setPttHeld = useCallback(
    (held: boolean) => {
      if (pttHeldRef.current === held) return;
      setPttHeldDirect(held);
      if (!voiceMediaAdapter.available || !mediaConnectedRef.current) return;
      if (micModeRef.current !== 'ptt') return;
      if (!held) {
        void voiceMediaAdapter
          .setMicrophoneEnabled(false, DEFAULT_AUDIO_CAPTURE_OPTIONS)
          .catch(() => {});
        return;
      }
      void voiceMediaAdapter
        .setMicrophoneEnabled(true, DEFAULT_AUDIO_CAPTURE_OPTIONS)
        .then((enabled) => {
          if (!enabled && pttHeldRef.current) {
            setPttHeldDirect(false);
          }
        })
        .catch((err) => {
          setPttHeldDirect(false);
          showToast(
            err instanceof Error
              ? err.message
              : 'Could not enable microphone. You can still listen to the call.',
            'warning',
          );
        });
    },
    [setPttHeldDirect, showToast],
  );

  // Desktop Spacebar hold-to-talk when PTT mode is active and connected.
  useEffect(() => {
    if (
      Platform.OS !== 'web' ||
      !voiceMediaAdapter.available ||
      !audioStatus.connected ||
      micMode !== 'ptt' ||
      typeof window === 'undefined'
    ) {
      return undefined;
    }
    const isIgnored = (target: EventTarget | null) => {
      if (!target || typeof target !== 'object') return false;
      const el = target as {
        tagName?: string;
        isContentEditable?: boolean;
        getAttribute?: (name: string) => string | null;
      };
      return isTypingOrInteractivePttTarget(
        el.tagName,
        Boolean(el.isContentEditable),
        typeof el.getAttribute === 'function' ? el.getAttribute('role') : null,
      );
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.code !== 'Space' ||
        event.repeat ||
        event.metaKey ||
        event.ctrlKey ||
        event.altKey ||
        isIgnored(event.target)
      ) {
        return;
      }
      event.preventDefault();
      setPttHeld(true);
    };
    const onKeyUp = (event: KeyboardEvent) => {
      if (event.code !== 'Space' || !pttHeldRef.current) return;
      event.preventDefault();
      setPttHeld(false);
    };
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('keyup', onKeyUp);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('keyup', onKeyUp);
    };
  }, [audioStatus.connected, micMode, setPttHeld]);

  // Safety release so a lost pointerup, tab blur, or backgrounding never leaves PTT stuck hot.
  useEffect(() => {
    if (!pttHeld) return undefined;
    const release = () => setPttHeld(false);
    if (Platform.OS !== 'web') {
      // Locking the screen or an incoming phone call can swallow the button release.
      const subscription = AppState.addEventListener('change', (next) => {
        if (next !== 'active') release();
      });
      return () => subscription.remove();
    }
    if (typeof window === 'undefined') return undefined;
    const onVisibilityChange = () => {
      if (typeof document !== 'undefined' && document.hidden) {
        release();
      }
    };
    window.addEventListener('blur', release);
    window.addEventListener('mouseup', release);
    window.addEventListener('touchend', release);
    window.addEventListener('touchcancel', release);
    window.addEventListener('pointercancel', release);
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => {
      window.removeEventListener('blur', release);
      window.removeEventListener('mouseup', release);
      window.removeEventListener('touchend', release);
      window.removeEventListener('touchcancel', release);
      window.removeEventListener('pointercancel', release);
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, [pttHeld, setPttHeld]);

  const resumeAudioPlayback = useCallback(async (): Promise<boolean> => {
    if (!voiceMediaAdapter.available) return false;
    const allowed = await voiceMediaAdapter.resumeAudio();
    if (!allowed) {
      showToast('Browser still blocked call audio playback. Click again to allow.', 'warning');
    }
    return allowed;
  }, [showToast]);

  const retryMicrophone = useCallback(async (): Promise<void> => {
    if (!voiceMediaAdapter.available || !mediaConnectedRef.current) return;
    if (micModeRef.current === 'open') {
      try {
        const enabled = await runWithMicStarting(() =>
          voiceMediaAdapter.setMicrophoneEnabled(true, DEFAULT_AUDIO_CAPTURE_OPTIONS),
        );
        setMicMutedDirect(!enabled);
      } catch (err) {
        setMicMutedDirect(true);
        showToast(
          err instanceof Error
            ? err.message
            : 'Could not enable microphone. You can still listen to the call.',
          'warning',
        );
      }
    } else {
      voiceMediaAdapter.clearError();
      showToast('Hold the mic button or Spacebar to talk.', 'info');
    }
  }, [runWithMicStarting, setMicMutedDirect, showToast]);

  const clearAudioError = useCallback(() => {
    voiceMediaAdapter.clearError();
  }, []);

  const connectAudio = useCallback(
    async (callId: string): Promise<void> => {
      if (!voiceMediaAdapter.available) {
        showToast("Audio isn't available in this version yet.", 'info');
        return;
      }
      const started = beginAudioAttempt(audioAttemptRef.current, callId);
      audioAttemptRef.current = started.state;
      const { attempt } = started;
      setBusyCallId(callId);
      try {
        const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
        const res = await api.joinCall(callId);
        if (authPhaseRef.current !== 'authenticated') return;
        storeCallIfFresh(res.call, sseEpochBefore, { bumpEpoch: true });
        if (
          res.call.ended_at !== null ||
          !isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId)
        ) {
          return;
        }
        await connectWithTicket(
          callId,
          {
            url: res.url,
            identity: res.identity,
            token: res.token,
            expires_at: res.expires_at,
          },
          attempt,
        );
      } catch (err) {
        if (isAudioAttemptCurrent(audioAttemptRef.current, attempt, callId)) {
          audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current, callId).state;
        }
        throw err;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, connectWithTicket, showToast, storeCallIfFresh],
  );

  const startCall = useCallback(
    async (title = '', projectOverride?: string): Promise<Call> => {
      const slug = (projectOverride ?? activeProjectRef.current).trim();
      if (!slug) throw new Error('Select a project before starting a call');
      setBusyCallId('__starting__');
      try {
        const call = await api.startCall(slug, title.trim());
        storeCallIfFresh(call, 0, { bumpEpoch: true });
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, storeCallIfFresh],
  );

  const joinCall = useCallback(
    async (callId: string): Promise<Call> => {
      const started = voiceMediaAdapter.available
        ? beginAudioAttempt(audioAttemptRef.current, callId)
        : null;
      if (started) {
        audioAttemptRef.current = started.state;
      }
      setBusyCallId(callId);
      try {
        const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
        const res = await api.joinCall(callId);
        if (authPhaseRef.current !== 'authenticated') return res.call;
        storeCallIfFresh(res.call, sseEpochBefore, { bumpEpoch: true });
        if (!voiceMediaAdapter.available || !started) {
          showToast("Joined call. Audio isn't available in this version yet.", 'info');
          return res.call;
        }
        if (
          res.call.ended_at !== null ||
          !isAudioAttemptCurrent(audioAttemptRef.current, started.attempt, callId)
        ) {
          return res.call;
        }
        // Pass the short-lived LiveKit ticket directly into connect; never retain or log it.
        await connectWithTicket(
          callId,
          {
            url: res.url,
            identity: res.identity,
            token: res.token,
            expires_at: res.expires_at,
          },
          started.attempt,
        );
        return res.call;
      } catch (err) {
        if (started && isAudioAttemptCurrent(audioAttemptRef.current, started.attempt, callId)) {
          audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current, callId).state;
        }
        throw err;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, connectWithTicket, showToast, storeCallIfFresh],
  );

  const leaveCall = useCallback(
    async (callId: string): Promise<Call> => {
      setBusyCallId(callId);
      if (audioCallIdRef.current === callId) {
        void disconnectAudio();
      } else if (audioAttemptRef.current.callId === callId) {
        audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current, callId).state;
      }
      try {
        const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
        const call = await api.leaveCall(callId);
        storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
        if (audioCallIdRef.current === null || audioCallIdRef.current === callId) {
          setPttHeldDirect(false);
        }
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, disconnectAudio, setPttHeldDirect, storeCallIfFresh],
  );

  const endCall = useCallback(
    async (callId: string): Promise<Call> => {
      setBusyCallId(callId);
      if (audioCallIdRef.current === callId) {
        void disconnectAudio();
      } else if (audioAttemptRef.current.callId === callId) {
        audioAttemptRef.current = cancelAudioAttempt(audioAttemptRef.current, callId).state;
      }
      try {
        const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
        const call = await api.endCall(callId);
        storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
        if (audioCallIdRef.current === null || audioCallIdRef.current === callId) {
          setPttHeldDirect(false);
        }
        return call;
      } finally {
        setBusyCallId(null);
      }
    },
    [api, disconnectAudio, setPttHeldDirect, storeCallIfFresh],
  );

  const setCallActions = useCallback(
    async (callId: string, enabled: boolean): Promise<Call> => {
      const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
      const call = await api.setCallActions(callId, enabled);
      storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
      return call;
    },
    [api, storeCallIfFresh],
  );

  const inviteAgent = useCallback(
    async (callId: string, agentId: string): Promise<Call> => {
      const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
      const call = await api.inviteCallAgent(callId, agentId);
      storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
      return call;
    },
    [api, storeCallIfFresh],
  );

  const removeAgent = useCallback(
    async (callId: string, agentId: string): Promise<Call> => {
      const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
      const call = await api.removeCallAgent(callId, agentId);
      storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
      return call;
    },
    [api, storeCallIfFresh],
  );

  const callOnAgent = useCallback(
    async (callId: string, agentId: string): Promise<Call> => {
      const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
      const call = await api.callOnAgent(callId, agentId);
      storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
      return call;
    },
    [api, storeCallIfFresh],
  );

  const dismissHand = useCallback(
    async (callId: string, agentId: string): Promise<Call> => {
      const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
      const call = await api.dismissHand(callId, agentId);
      storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
      return call;
    },
    [api, storeCallIfFresh],
  );

  const interruptCall = useCallback(
    async (callId: string): Promise<Call> => {
      const sseEpochBefore = callSseEpochRef.current.get(callId) ?? 0;
      const call = await api.interruptCall(callId);
      storeCallIfFresh(call, sseEpochBefore, { bumpEpoch: true });
      return call;
    },
    [api, storeCallIfFresh],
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

  const shareScreenshot = useCallback(
    async (call: Call, image: CallImage): Promise<CallLine> => {
      const attachment = await api.uploadAttachment({
        project_slug: call.project_slug,
        ...image,
      });
      const line = await api.shareCallScreenshot(call.id, { attachment_id: attachment.id });
      // Also sent as a caption; merged here so it shows even while the event stream is down.
      setLinesByCallId((prev) => ({
        ...prev,
        [call.id]: mergeCallCaption(prev[call.id] ?? [], line),
      }));
      return line;
    },
    [api],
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
  activeCallIdRef.current = activeCall?.id ?? null;

  // Native iOS / Android do not use Web SSE; poll open/active calls incrementally over REST
  // so transcripts, participants, raised hands, proposals, and call state stay live.
  const hasNativeLiveTargets = useMemo(
    () =>
      Platform.OS !== 'web' &&
      collectNativePollCallIds({
        openCallIds: openCallIdsRef.current,
        audioCallId,
        activeCallId: activeCall?.id ?? null,
        callsById,
      }).length > 0,
    [activeCall?.id, audioCallId, callsById, openCallVersion],
  );

  useEffect(() => {
    if (Platform.OS === 'web' || authPhase !== 'authenticated' || !voiceEnabled) {
      return undefined;
    }

    let cancelled = false;
    let inFlight = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let lastAppState: string = AppState.currentState ?? 'active';

    const scheduleNext = (delayMs: number) => {
      if (cancelled) return;
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        timer = null;
        void runNativeVoiceSync();
      }, delayMs);
    };

    const runNativeVoiceSync = async () => {
      if (cancelled || inFlight) return;
      if (AppState.currentState === 'background') {
        return;
      }
      inFlight = true;
      let nextDelay = NATIVE_VOICE_IDLE_POLL_MS;
      try {
        const targetIds = collectNativePollCallIds({
          openCallIds: openCallIdsRef.current,
          audioCallId: audioCallIdRef.current,
          activeCallId: activeCallIdRef.current,
          callsById: callsByIdRef.current,
        });
        if (targetIds.length > 0) {
          await Promise.all(
            targetIds.map((id) => loadCallBundle(id).catch(() => null)),
          );
          const remainingTargets = collectNativePollCallIds({
            openCallIds: openCallIdsRef.current,
            audioCallId: audioCallIdRef.current,
            activeCallId: activeCallIdRef.current,
            callsById: callsByIdRef.current,
          });
          nextDelay =
            remainingTargets.length > 0
              ? NATIVE_VOICE_ACTIVE_POLL_MS
              : NATIVE_VOICE_IDLE_POLL_MS;
        } else {
          await refreshCalls(undefined, { silent: true }).catch(() => null);
          const postIdleTargets = collectNativePollCallIds({
            openCallIds: openCallIdsRef.current,
            audioCallId: audioCallIdRef.current,
            activeCallId: activeCallIdRef.current,
            callsById: callsByIdRef.current,
          });
          nextDelay =
            postIdleTargets.length > 0
              ? NATIVE_VOICE_ACTIVE_POLL_MS
              : NATIVE_VOICE_IDLE_POLL_MS;
        }
      } finally {
        inFlight = false;
        if (!cancelled && AppState.currentState !== 'background') {
          scheduleNext(nextDelay);
        }
      }
    };

    scheduleNext(
      hasNativeLiveTargets ? NATIVE_VOICE_ACTIVE_POLL_MS : NATIVE_VOICE_IDLE_POLL_MS,
    );

    const sub = AppState.addEventListener('change', (nextState) => {
      const wasBackground = lastAppState !== 'active';
      lastAppState = nextState;
      if (nextState === 'background') {
        if (timer) {
          clearTimeout(timer);
          timer = null;
        }
      } else if (nextState === 'active' && wasBackground) {
        if (timer) {
          clearTimeout(timer);
          timer = null;
        }
        void runNativeVoiceSync();
      }
    });

    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
      sub.remove();
    };
  }, [authPhase, hasNativeLiveTargets, loadCallBundle, refreshCalls, voiceEnabled]);

  const barCall = useMemo(
    () =>
      resolveCallBarCall({
        audioCallId,
        audioConnected: audioStatus.connected,
        audioConnecting: audioStatus.connecting,
        callsById,
        activeCall,
      }),
    [activeCall, audioCallId, audioStatus.connected, audioStatus.connecting, callsById],
  );

  const availabilityValue = useMemo<VoiceAvailabilityValue>(
    () => ({
      voiceChecked,
      voiceEnabled,
      activeCall,
      barCall,
    }),
    [voiceChecked, voiceEnabled, activeCall, barCall],
  );

  const captionsValue = useMemo<VoiceCaptionsContextValue>(
    () => ({
      linesByCallId,
      captionUpdatedAtByCallId,
      audioCallId,
      activeAudioSpeakers,
    }),
    [activeAudioSpeakers, audioCallId, captionUpdatedAtByCallId, linesByCallId],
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
      audioCallId,
      audioConnected: audioStatus.connected,
      audioConnecting: audioStatus.connecting,
      audioReconnecting: audioStatus.reconnecting,
      audioMuted: audioStatus.muted,
      audioMicStarting,
      audioCanPlayback: audioStatus.canPlaybackAudio,
      audioError: audioStatus.error,
      barCall,
      micMode,
      micMuted,
      pttHeld,
      disclosureOpen,
      setMicMode,
      toggleMicMuted,
      setPttHeld,
      setDisclosureOpen,
      connectAudio,
      disconnectAudio,
      resumeAudioPlayback,
      retryMicrophone,
      clearAudioError,
      registerOpenCall,
      refreshVoice,
      refreshCalls,
      loadCallBundle,
      refreshCallProposals,
      startCall,
      joinCall,
      leaveCall,
      endCall,
      setCallActions,
      inviteAgent,
      removeAgent,
      callOnAgent,
      dismissHand,
      interruptCall,
      shareScreenshot,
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
      audioCallId,
      audioStatus,
      audioMicStarting,
      barCall,
      micMode,
      micMuted,
      pttHeld,
      disclosureOpen,
      setMicMode,
      toggleMicMuted,
      setPttHeld,
      connectAudio,
      disconnectAudio,
      resumeAudioPlayback,
      retryMicrophone,
      clearAudioError,
      registerOpenCall,
      refreshVoice,
      refreshCalls,
      loadCallBundle,
      refreshCallProposals,
      startCall,
      joinCall,
      leaveCall,
      endCall,
      setCallActions,
      inviteAgent,
      removeAgent,
      callOnAgent,
      dismissHand,
      interruptCall,
      shareScreenshot,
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
      return {
        lines: EMPTY_LINES,
        updatedAtByKey: EMPTY_TIMESTAMPS,
        activeAudioSpeakers: EMPTY_SPEAKERS,
      };
    }
    return {
      lines: ctx.linesByCallId[callId] ?? EMPTY_LINES,
      updatedAtByKey: ctx.captionUpdatedAtByCallId[callId] ?? EMPTY_TIMESTAMPS,
      activeAudioSpeakers:
        ctx.audioCallId === callId ? ctx.activeAudioSpeakers : EMPTY_SPEAKERS,
    };
  }, [
    callId,
    ctx.activeAudioSpeakers,
    ctx.audioCallId,
    ctx.captionUpdatedAtByCallId,
    ctx.linesByCallId,
  ]);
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
