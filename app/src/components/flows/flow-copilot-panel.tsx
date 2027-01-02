import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Keyboard,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  useWindowDimensions,
  View,
  type ViewStyle,
} from 'react-native';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import Animated, {
  Extrapolation,
  interpolate,
  ReduceMotion,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withSpring,
  withTiming,
} from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { scheduleOnRN } from 'react-native-worklets';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput, type BridgeTextInputRef } from '@/components/bridge-text-input';
import { DictationCapsuleControl } from '@/components/dictation-waveform';
import { Icon } from '@/components/icon';
import { KeyboardSpacer } from '@/components/keyboard-spacer';
import { RelativeTime } from '@/components/relative-time';
import { sortSelectableAgents } from '@/lib/agent-prompt-creators';
import {
  type DictationStatus,
  formatDictationError,
  mergeDictationTranscript,
} from '@/lib/dictation';
import {
  type CopilotDrawerBounds,
  type FlowCopilotDrawerDetent,
  clampCopilotDrawerHeight,
  computeCopilotDrawerBounds,
  computeCopilotTabBarClearance,
  resolveCopilotDrawerSnap,
} from '@/lib/flows-helpers';
import {
  type DictationSession,
  isDictationSupported,
  startLiveDictation,
} from '@/lib/speech-dictation';
import { voiceMediaAdapter } from '@/lib/voice-media';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentPresence, Message } from '@/types/bridge';
import type { FlowDraft, FlowRecord, FlowStepDiffKind } from '@/types/flows';

export type { FlowCopilotDrawerDetent };

export interface FlowCopilotPanelProps {
  visible: boolean;
  inline?: boolean;
  /**
   * Keep mounted as a persistent resizable bottom drawer on mobile even when minimized (`visible={false}`).
   * Defaults to `true` when `!inline`.
   */
  persistentDrawer?: boolean;
  /** Target detent when opened programmatically (`'half' | 'expanded'`). Defaults to `'half'`. */
  defaultOpenDetent?: 'half' | 'expanded';
  /** Imperative snap trigger from parent (increment `nonce` to snap even if already open). */
  snapRequest?: { detent: FlowCopilotDrawerDetent; nonce: number } | null;
  /** Notifies parent whenever the drawer settles into a detent via drag or tap. */
  onDetentChange?: (detent: FlowCopilotDrawerDetent) => void;
  projectSlug: string;
  activeFlow?: FlowRecord | null;
  draft: FlowDraft | null;
  agents: AgentPresence[];
  messages: Message[];
  busy?: boolean;
  onClose: () => void;
  onStartDraft: (opts: { prompt?: string; flowId?: string; agentId?: string }) => Promise<void>;
  onSendRefinement: (prompt: string, agentId?: string) => Promise<void>;
  onDryRunDraft: () => Promise<void>;
  onPublishDraft: () => Promise<void>;
  onDiscardDraft: () => Promise<void>;
  onOpenDraftThread?: (threadId: string) => void;
}

const DRAWER_HEADER_HEIGHT = 64;

const WEB_HANDLE_STYLE: ViewStyle | undefined =
  Platform.OS === 'web'
    ? ({
        cursor: 'ns-resize',
        touchAction: 'none',
        userSelect: 'none',
      } as unknown as ViewStyle)
    : undefined;

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function detentSnapHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }
}

/** UI-thread worklet mirror of `resolveCopilotDrawerSnap` for zero-lag 120fps drawer release. */
function resolveSnapWorklet(
  currentHeight: number,
  velocityY: number,
  collapsedHeight: number,
  minOpenHeight: number,
  halfHeight: number,
  maxHeight: number,
): { detentCode: number; height: number } {
  'worklet';
  const h = Math.max(collapsedHeight, Math.min(maxHeight, Math.round(currentHeight)));
  const v = Number.isFinite(velocityY) ? velocityY : 0;

  if (v < -520) {
    if (h >= halfHeight - 24 || v < -1300) {
      return { detentCode: 2, height: maxHeight };
    }
    return { detentCode: 1, height: halfHeight };
  }

  if (v > 520) {
    if (h <= halfHeight + 24 || v > 1300) {
      return { detentCode: 0, height: collapsedHeight };
    }
    return { detentCode: 1, height: halfHeight };
  }

  const collapseCutoff =
    collapsedHeight + Math.min(64, (minOpenHeight - collapsedHeight) * 0.65);
  if (h <= collapseCutoff) {
    return { detentCode: 0, height: collapsedHeight };
  }

  if (Math.abs(h - maxHeight) <= 28) {
    return { detentCode: 2, height: maxHeight };
  }
  if (Math.abs(h - halfHeight) <= 28) {
    return { detentCode: 1, height: halfHeight };
  }

  const customHeight = Math.max(minOpenHeight, Math.min(maxHeight, h));
  const midpoint = (halfHeight + maxHeight) * 0.5;
  return {
    detentCode: customHeight >= midpoint ? 2 : 1,
    height: customHeight,
  };
}

function detentFromCode(code: number): FlowCopilotDrawerDetent {
  if (code <= 0) return 'collapsed';
  if (code === 1) return 'half';
  return 'expanded';
}

function heightForDetent(detent: FlowCopilotDrawerDetent, bounds: CopilotDrawerBounds): number {
  if (detent === 'collapsed') return bounds.collapsedHeight;
  if (detent === 'half') return bounds.halfHeight;
  return bounds.maxHeight;
}

function isCanvasSyncMessage(msg: Message): boolean {
  if (msg.source === 'system') return true;
  if (msg.external_ref?.startsWith('flow-draft-edit:')) return true;
  return msg.body.trim().startsWith('[Canvas Edit');
}

function isUserMessage(msg: Message, agentIds: ReadonlySet<string>): boolean {
  if (isCanvasSyncMessage(msg)) return false;
  if (msg.source === 'mcp' || msg.source === 'dispatched') return false;
  if (agentIds.has(msg.author_id.toLowerCase())) return false;
  return true;
}

function diffBadgeSpec(kind: FlowStepDiffKind): {
  label: string;
  tone: 'success' | 'warning' | 'accent';
} {
  switch (kind) {
    case 'added':
      return { label: '+ Added', tone: 'success' };
    case 'updated':
      return { label: '~ Updated', tone: 'warning' };
    case 'draft_block':
      return { label: '✦ Draft Block', tone: 'accent' };
  }
}

export function FlowCopilotPanel({
  visible,
  inline = false,
  persistentDrawer = true,
  defaultOpenDetent = 'half',
  snapRequest = null,
  onDetentChange,
  projectSlug,
  activeFlow = null,
  draft,
  agents,
  messages,
  busy = false,
  onClose,
  onStartDraft,
  onSendRefinement,
  onDryRunDraft,
  onPublishDraft,
  onDiscardDraft,
  onOpenDraftThread,
}: FlowCopilotPanelProps) {
  const { colors } = useAppTheme();
  const { humanMembersById } = useBridgeStore();
  const insets = useSafeAreaInsets();
  const { height: windowHeight } = useWindowDimensions();
  const reducedMotion = Boolean(useReducedMotion());

  const scrollRef = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const inputRef = useRef<BridgeTextInputRef | null>(null);

  const [promptInput, setPromptInput] = useState('');
  const promptInputRef = useRef(promptInput);
  promptInputRef.current = promptInput;
  const [selectedAgentId, setSelectedAgentId] = useState<string>('');
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  // Voice-to-Flow live dictation state (Bridge Right Capsule with 120fps RMS waveform)
  const [dictationStatus, setDictationStatus] = useState<DictationStatus>('idle');
  const dictationStatusRef = useRef<DictationStatus>('idle');
  dictationStatusRef.current = dictationStatus;
  const dictationSessionRef = useRef<DictationSession | null>(null);
  const dictationBaseTextRef = useRef<string>('');
  const dictationLevel = useSharedValue(0);

  const abortActiveDictation = useCallback(() => {
    const session = dictationSessionRef.current;
    dictationSessionRef.current = null;
    if (session) {
      session.cancel();
    }
    dictationStatusRef.current = 'idle';
    setDictationStatus('idle');
    dictationLevel.set(0);
  }, [dictationLevel]);

  useEffect(() => {
    return () => {
      abortActiveDictation();
    };
  }, [abortActiveDictation]);

  // Mobile persistent resizable drawer geometry & state
  const estimatedContainerHeight = Math.max(
    420,
    windowHeight - (Platform.OS === 'web' ? 112 : insets.top + 52),
  );
  const [containerHeight, setContainerHeight] = useState<number>(estimatedContainerHeight);

  const tabBarClearance = useMemo(
    () => computeCopilotTabBarClearance(Platform.OS, insets.bottom),
    [insets.bottom],
  );

  const bounds = useMemo(
    () => computeCopilotDrawerBounds(containerHeight, tabBarClearance, DRAWER_HEADER_HEIGHT),
    [containerHeight, tabBarClearance],
  );
  const boundsRef = useRef(bounds);
  boundsRef.current = bounds;

  const initialDetent: FlowCopilotDrawerDetent = visible ? defaultOpenDetent : 'collapsed';
  const [detent, setDetent] = useState<FlowCopilotDrawerDetent>(initialDetent);
  const detentRef = useRef<FlowCopilotDrawerDetent>(initialDetent);
  detentRef.current = detent;

  const customHeightRef = useRef<number | null>(null);

  const drawerHeightSV = useSharedValue(heightForDetent(initialDetent, bounds));
  const dragStartHeightSV = useSharedValue(heightForDetent(initialDetent, bounds));
  const isDraggingSV = useSharedValue(false);
  const dragZoneSV = useSharedValue(initialDetent === 'collapsed' ? 0 : initialDetent === 'half' ? 1 : 2);
  const boundsCollapsedSV = useSharedValue(bounds.collapsedHeight);
  const boundsMinOpenSV = useSharedValue(bounds.minOpenHeight);
  const boundsHalfSV = useSharedValue(bounds.halfHeight);
  const boundsMaxSV = useSharedValue(bounds.maxHeight);

  // Keep UI-thread bounds synced and adjust resting height on viewport resize/orientation change.
  useEffect(() => {
    boundsCollapsedSV.set(bounds.collapsedHeight);
    boundsMinOpenSV.set(bounds.minOpenHeight);
    boundsHalfSV.set(bounds.halfHeight);
    boundsMaxSV.set(bounds.maxHeight);

    if (!isDraggingSV.get()) {
      const targetH =
        detentRef.current === 'collapsed'
          ? bounds.collapsedHeight
          : customHeightRef.current !== null
            ? clampCopilotDrawerHeight(customHeightRef.current, bounds)
            : heightForDetent(detentRef.current, bounds);
      drawerHeightSV.set(targetH);
    }
  }, [
    bounds,
    boundsCollapsedSV,
    boundsHalfSV,
    boundsMaxSV,
    boundsMinOpenSV,
    drawerHeightSV,
    isDraggingSV,
  ]);

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const onDetentChangeRef = useRef(onDetentChange);
  onDetentChangeRef.current = onDetentChange;

  const animateDrawerTo = useCallback(
    (
      nextDetent: FlowCopilotDrawerDetent,
      explicitHeight?: number,
      opts?: { velocity?: number; notifyParent?: boolean; haptic?: boolean },
    ) => {
      const b = boundsRef.current;
      const targetHeight = clampCopilotDrawerHeight(
        explicitHeight ?? heightForDetent(nextDetent, b),
        b,
      );
      customHeightRef.current =
        nextDetent === 'collapsed' || explicitHeight === undefined ? null : targetHeight;

      if (nextDetent === 'collapsed') {
        Keyboard.dismiss();
      }

      if (reducedMotion) {
        drawerHeightSV.set(targetHeight);
      } else {
        drawerHeightSV.set(
          withSpring(targetHeight, {
            duration: 300,
            dampingRatio: 0.85,
            ...(opts?.velocity !== undefined ? { velocity: opts.velocity } : {}),
            reduceMotion: ReduceMotion.System,
          }),
        );
      }

      setDetent(nextDetent);
      detentRef.current = nextDetent;
      dragZoneSV.set(nextDetent === 'collapsed' ? 0 : nextDetent === 'half' ? 1 : 2);

      if (opts?.haptic) {
        detentSnapHaptic();
      }
      if (opts?.notifyParent !== false) {
        onDetentChangeRef.current?.(nextDetent);
        if (nextDetent === 'collapsed') {
          onCloseRef.current();
        }
      }
    },
    [dragZoneSV, drawerHeightSV, reducedMotion],
  );

  const animateDrawerToRef = useRef(animateDrawerTo);
  animateDrawerToRef.current = animateDrawerTo;

  // Sync external `visible` prop flips with drawer detent.
  const prevVisibleRef = useRef(visible);
  useEffect(() => {
    if (inline) return;
    if (visible !== prevVisibleRef.current) {
      prevVisibleRef.current = visible;
      if (visible) {
        if (detentRef.current === 'collapsed') {
          animateDrawerTo(defaultOpenDetent, undefined, { notifyParent: false });
        }
      } else if (detentRef.current !== 'collapsed') {
        animateDrawerTo('collapsed', undefined, { notifyParent: false });
      }
    }
  }, [animateDrawerTo, defaultOpenDetent, inline, visible]);

  // Handle imperative snap requests from parent (e.g. tapping Copilot / Draft buttons).
  const lastSnapNonceRef = useRef<number | null>(null);
  useEffect(() => {
    if (inline || !snapRequest) return;
    if (lastSnapNonceRef.current === snapRequest.nonce) return;
    lastSnapNonceRef.current = snapRequest.nonce;
    animateDrawerTo(snapRequest.detent, undefined, { haptic: true });
  }, [animateDrawerTo, inline, snapRequest]);

  // Ensure drawer expands smoothly when keyboard rises on native while chatting at half height.
  useEffect(() => {
    if (inline || Platform.OS === 'web') return;
    const sub = Keyboard.addListener('keyboardWillShow', () => {
      if (detentRef.current === 'half') {
        animateDrawerTo('expanded', undefined, { notifyParent: true });
      }
    });
    return () => sub.remove();
  }, [animateDrawerTo, inline]);

  const handleGestureCommit = useCallback((detentCode: number, settledHeight: number) => {
    const nextDetent = detentFromCode(detentCode);
    customHeightRef.current = nextDetent === 'collapsed' ? null : settledHeight;
    if (nextDetent === 'collapsed') {
      Keyboard.dismiss();
    }
    setDetent(nextDetent);
    detentRef.current = nextDetent;
    detentSnapHaptic();
    onDetentChangeRef.current?.(nextDetent);
    if (nextDetent === 'collapsed') {
      onCloseRef.current();
    }
  }, []);

  // Native 120fps Pan Gesture on the top grab handle + header bar.
  const nativeHeaderPanGesture = useMemo(() => {
    return Gesture.Pan()
      .enabled(Platform.OS !== 'web' && !inline)
      .minDistance(4)
      .shouldCancelWhenOutside(false)
      .onStart(() => {
        isDraggingSV.set(true);
        dragStartHeightSV.set(drawerHeightSV.get());
      })
      .onUpdate((e) => {
        const minH = boundsCollapsedSV.get();
        const halfH = boundsHalfSV.get();
        const maxH = boundsMaxSV.get();
        const raw = dragStartHeightSV.get() - e.translationY;
        let nextH = raw;
        if (raw > maxH) {
          nextH = maxH + (raw - maxH) * 0.16;
        } else if (raw < minH) {
          nextH = minH - (minH - raw) * 0.12;
        }
        drawerHeightSV.set(nextH);

        const zone =
          nextH <= minH + 40
            ? 0
            : nextH >= (halfH + maxH) * 0.5
              ? 2
              : 1;
        if (zone !== dragZoneSV.get()) {
          dragZoneSV.set(zone);
          scheduleOnRN(selectionHaptic);
        }
      })
      .onEnd((e) => {
        isDraggingSV.set(false);
        const snap = resolveSnapWorklet(
          drawerHeightSV.get(),
          e.velocityY,
          boundsCollapsedSV.get(),
          boundsMinOpenSV.get(),
          boundsHalfSV.get(),
          boundsMaxSV.get(),
        );
        drawerHeightSV.set(
          withSpring(snap.height, {
            duration: 300,
            dampingRatio: 0.85,
            velocity: -e.velocityY,
            reduceMotion: ReduceMotion.System,
          }),
        );
        dragZoneSV.set(snap.detentCode);
        scheduleOnRN(handleGestureCommit, snap.detentCode, snap.height);
      })
      .onFinalize(() => {
        if (isDraggingSV.get()) {
          isDraggingSV.set(false);
          const snap = resolveSnapWorklet(
            drawerHeightSV.get(),
            0,
            boundsCollapsedSV.get(),
            boundsMinOpenSV.get(),
            boundsHalfSV.get(),
            boundsMaxSV.get(),
          );
          drawerHeightSV.set(
            withSpring(snap.height, {
              duration: 300,
              dampingRatio: 0.85,
              reduceMotion: ReduceMotion.System,
            }),
          );
          dragZoneSV.set(snap.detentCode);
          scheduleOnRN(handleGestureCommit, snap.detentCode, snap.height);
        }
      });
  }, [
    boundsCollapsedSV,
    boundsHalfSV,
    boundsMaxSV,
    boundsMinOpenSV,
    dragStartHeightSV,
    dragZoneSV,
    drawerHeightSV,
    handleGestureCommit,
    inline,
    isDraggingSV,
  ]);

  // Web DOM pointer drag handler (attached directly via ref because react-native-web strips onPointerDown JSX props).
  const drawerHandleRef = useRef<React.ComponentRef<typeof View> | null>(null);
  const webDragRef = useRef<{
    active: boolean;
    moved: boolean;
    startY: number;
    startHeight: number;
    lastY: number;
    lastTs: number;
    velocityY: number;
  }>({
    active: false,
    moved: false,
    startY: 0,
    startHeight: 0,
    lastY: 0,
    lastTs: 0,
    velocityY: 0,
  });

  const isWebDrawerMounted = Platform.OS === 'web' && !inline && (persistentDrawer || visible);

  useEffect(() => {
    if (!isWebDrawerMounted || typeof window === 'undefined') return;
    const el = drawerHandleRef.current as unknown as HTMLElement | null;
    if (!el || typeof el.addEventListener !== 'function') return;

    let activeMove: ((ev: PointerEvent) => void) | null = null;
    let activeUp: (() => void) | null = null;

    const cleanupWindowListeners = () => {
      if (activeMove) {
        window.removeEventListener('pointermove', activeMove);
        activeMove = null;
      }
      if (activeUp) {
        window.removeEventListener('pointerup', activeUp);
        window.removeEventListener('pointercancel', activeUp);
        activeUp = null;
      }
    };

    const onPointerDown = (ev: PointerEvent) => {
      if (ev.pointerType === 'mouse' && ev.button !== 0) return;
      const target = ev.target as HTMLElement | null;
      if (
        target?.closest?.(
          '[data-testid="copilot-drawer-minimize-btn"], [data-testid="copilot-drawer-expand-btn"]',
        )
      ) {
        return;
      }

      cleanupWindowListeners();
      const now = Date.now();
      const startHeight = drawerHeightSV.get();
      webDragRef.current = {
        active: true,
        moved: false,
        startY: ev.clientY,
        startHeight,
        lastY: ev.clientY,
        lastTs: now,
        velocityY: 0,
      };
      isDraggingSV.set(true);

      const onMove = (moveEv: PointerEvent) => {
        const st = webDragRef.current;
        if (!st.active) return;
        const dy = moveEv.clientY - st.startY;
        if (Math.abs(dy) >= 4) {
          st.moved = true;
          moveEv.preventDefault();
        }
        const dt = Math.max(1, Date.now() - st.lastTs);
        st.velocityY = ((moveEv.clientY - st.lastY) / dt) * 1000;
        st.lastY = moveEv.clientY;
        st.lastTs = Date.now();

        const b = boundsRef.current;
        const nextH = clampCopilotDrawerHeight(st.startHeight - dy, b);
        drawerHeightSV.set(nextH);
      };

      const onUp = () => {
        const st = webDragRef.current;
        if (!st.active) return;
        st.active = false;
        isDraggingSV.set(false);
        cleanupWindowListeners();

        if (!st.moved) return;
        const b = boundsRef.current;
        const snap = resolveCopilotDrawerSnap(drawerHeightSV.get(), st.velocityY, b);
        animateDrawerToRef.current(snap.detent, snap.height, {
          velocity: -st.velocityY,
          notifyParent: true,
          haptic: false,
        });
        // Reset moved flag after any trailing click event settles.
        setTimeout(() => {
          webDragRef.current.moved = false;
        }, 50);
      };

      activeMove = onMove;
      activeUp = onUp;
      window.addEventListener('pointermove', onMove, { passive: false });
      window.addEventListener('pointerup', onUp);
      window.addEventListener('pointercancel', onUp);
    };

    el.addEventListener('pointerdown', onPointerDown);
    return () => {
      el.removeEventListener('pointerdown', onPointerDown);
      cleanupWindowListeners();
    };
  }, [drawerHeightSV, isDraggingSV, isWebDrawerMounted]);

  const drawerAnimStyle = useAnimatedStyle(() => {
    'worklet';
    return {
      height: drawerHeightSV.get(),
    };
  }, [drawerHeightSV]);

  // Smoothly cross-fade drawer content in at 120fps as user pulls the drawer above its collapsed cap,
  // keeping the skirt behind the iOS Liquid Glass navbar 100% clean solid surface when minimized.
  const bodyRevealStyle = useAnimatedStyle(() => {
    'worklet';
    const minH = boundsCollapsedSV.get();
    const h = drawerHeightSV.get();
    const opacity = interpolate(h, [minH + 6, minH + 44], [0, 1], Extrapolation.CLAMP);
    return { opacity };
  }, [boundsCollapsedSV, drawerHeightSV]);

  // Agent roster + linked thread messages
  const selectableAgents = useMemo(
    () => sortSelectableAgents(agents, { humanIds: humanMembersById.keys() }),
    [agents, humanMembersById],
  );

  const agentIdSet = useMemo(
    () => new Set(selectableAgents.map((a) => a.agent_id.toLowerCase())),
    [selectableAgents],
  );

  useEffect(() => {
    if (draft?.assigned_agent_id) {
      setSelectedAgentId(draft.assigned_agent_id);
      return;
    }
    setSelectedAgentId((prev) => {
      if (prev && selectableAgents.some((a) => a.agent_id === prev)) return prev;
      return selectableAgents[0]?.agent_id ?? '';
    });
  }, [draft?.assigned_agent_id, selectableAgents]);

  const threadMessages = useMemo(() => {
    if (!draft) return [];
    if (!draft.thread_id) return messages;
    const expectedChannel = `thread:${draft.thread_id}`;
    const matching = messages.filter(
      (m) => m.channel === expectedChannel || m.channel === draft.thread_id,
    );
    return matching.length > 0 ? matching : messages;
  }, [draft, messages]);

  useEffect(() => {
    if (threadMessages.length > 0 && (inline || detent !== 'collapsed')) {
      const id = setTimeout(() => {
        scrollRef.current?.scrollToEnd({ animated: true });
      }, 60);
      return () => clearTimeout(id);
    }
  }, [detent, inline, threadMessages.length, draft?.revision]);

  const activeAgent = useMemo(
    () => selectableAgents.find((a) => a.agent_id === selectedAgentId) ?? selectableAgents[0] ?? null,
    [selectableAgents, selectedAgentId],
  );

  const diffEntries = useMemo(() => {
    const lp = draft?.last_patch as
      | (Record<string, unknown> & { diff_step_ids?: Record<string, FlowStepDiffKind> })
      | null
      | undefined;
    if (!lp) return [] as Array<[string, FlowStepDiffKind]>;
    const map: Record<string, FlowStepDiffKind> = { ...(lp.diff_step_ids ?? {}) };
    if (Array.isArray(lp.added_steps)) {
      for (const id of lp.added_steps) {
        if (typeof id === 'string') map[id] = 'added';
      }
    }
    if (Array.isArray(lp.updated_steps)) {
      for (const id of lp.updated_steps) {
        if (typeof id === 'string' && !map[id]) map[id] = 'updated';
      }
    }
    if (Array.isArray(lp.synthesized_blocks)) {
      for (const id of lp.synthesized_blocks) {
        if (typeof id === 'string') map[id] = 'draft_block';
      }
    }
    return Object.entries(map) as Array<[string, FlowStepDiffKind]>;
  }, [draft?.last_patch]);

  const lastPatchSummary = useMemo(() => {
    const lp = draft?.last_patch as Record<string, unknown> | null | undefined;
    if (!lp) return '';
    if (typeof lp.summary === 'string' && lp.summary) return lp.summary;
    if (typeof lp.summary_line === 'string' && lp.summary_line) return lp.summary_line;
    return '';
  }, [draft?.last_patch]);

  const isLastPatchFromCanvas = useMemo(() => {
    const lp = draft?.last_patch as Record<string, unknown> | null | undefined;
    return lp?.source === 'canvas' || lp?.actor_kind === 'human' || lp?.actor_kind === 'user_canvas';
  }, [draft?.last_patch]);

  const showSyntheticSyncBanner = useMemo(() => {
    if (!draft || !isLastPatchFromCanvas) return false;
    const revMarker = `rev ${draft.revision}`;
    const altMarker = `r${draft.revision}`;
    return !threadMessages.some(
      (m) => isCanvasSyncMessage(m) && (m.body.includes(revMarker) || m.body.includes(altMarker)),
    );
  }, [draft, isLastPatchFromCanvas, threadMessages]);

  const handleSubmit = useCallback(
    async (explicitPrompt?: string) => {
      if (dictationStatusRef.current !== 'idle') {
        abortActiveDictation();
      }
      const text = (explicitPrompt ?? promptInputRef.current).trim();
      if (!text || submitting || busy) return;
      setSubmitting(true);
      setErrorMsg(null);
      try {
        if (!draft) {
          await onStartDraft({
            prompt: text,
            flowId: activeFlow?.id,
            agentId: activeAgent?.agent_id,
          });
        } else {
          await onSendRefinement(text, activeAgent?.agent_id);
        }
        setPromptInput('');
      } catch (err) {
        setErrorMsg(err instanceof Error ? err.message : 'Failed to send prompt to Flow Copilot.');
      } finally {
        setSubmitting(false);
      }
    },
    [abortActiveDictation, activeAgent?.agent_id, activeFlow?.id, busy, draft, onSendRefinement, onStartDraft, submitting],
  );

  // Stop live dictation cleanly if the drawer collapses or draft context changes.
  useEffect(() => {
    if (!inline && detent === 'collapsed' && dictationStatusRef.current !== 'idle') {
      abortActiveDictation();
    }
  }, [abortActiveDictation, detent, inline]);

  useEffect(() => {
    if (dictationStatusRef.current !== 'idle') {
      abortActiveDictation();
    }
  }, [abortActiveDictation, draft?.id]);

  const handlePromptTextChange = useCallback(
    (txt: string) => {
      if (dictationStatusRef.current !== 'idle') {
        // Preserve manual typing/paste edits cleanly instead of letting dictation overwrite them.
        abortActiveDictation();
      }
      setPromptInput(txt);
      if (errorMsg) setErrorMsg(null);
    },
    [abortActiveDictation, errorMsg],
  );

  const handleCancelDictation = useCallback(() => {
    if (Platform.OS === 'ios') {
      void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
    }
    const baseText = dictationBaseTextRef.current;
    abortActiveDictation();
    setPromptInput(baseText);
    if (typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(() => inputRef.current?.focus());
    }
  }, [abortActiveDictation]);

  const handleToggleDictation = useCallback(() => {
    if (dictationStatusRef.current === 'finalizing') {
      return;
    }
    if (dictationStatusRef.current !== 'idle') {
      if (Platform.OS === 'ios') {
        void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
      }
      const session = dictationSessionRef.current;
      if (session) {
        dictationStatusRef.current = 'finalizing';
        setDictationStatus('finalizing');
        dictationLevel.set(withTiming(0.14, { duration: 120 }));
        session.stop();
      } else {
        abortActiveDictation();
      }
      return;
    }

    if (!isDictationSupported()) {
      setErrorMsg(formatDictationError('unsupported'));
      return;
    }

    const audioState = voiceMediaAdapter.getState();
    if (audioState.connected || audioState.connecting) {
      setErrorMsg('Leave the active voice call before using dictation.');
      return;
    }

    setErrorMsg(null);
    if (Platform.OS === 'ios') {
      void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium).catch(() => {});
    }

    dictationBaseTextRef.current = promptInputRef.current;
    dictationStatusRef.current = 'connecting';
    setDictationStatus('connecting');
    dictationLevel.set(withTiming(0.24, { duration: 160 }));

    let endedSynchronously = false;
    const session = startLiveDictation({
      onListening: () => {
        dictationStatusRef.current = 'listening';
        setDictationStatus('listening');
      },
      onTranscript: (finalized, interim) => {
        const merged = mergeDictationTranscript(
          dictationBaseTextRef.current,
          finalized,
          interim,
        );
        setPromptInput(merged.displayText);
      },
      onLevel: (lvl) => {
        const clamped = Math.max(0.14, Math.min(1, lvl));
        dictationLevel.set(withTiming(clamped, { duration: 85 }));
      },
      onEnd: (finalized) => {
        endedSynchronously = true;
        dictationSessionRef.current = null;
        dictationStatusRef.current = 'idle';
        setDictationStatus('idle');
        dictationLevel.set(withTiming(0, { duration: 140 }));
        if (finalized.trim()) {
          const merged = mergeDictationTranscript(dictationBaseTextRef.current, finalized, '');
          setPromptInput(merged.committedText);
        }
        if (typeof requestAnimationFrame === 'function') {
          requestAnimationFrame(() => inputRef.current?.focus());
        }
      },
      onError: (_code, message) => {
        endedSynchronously = true;
        dictationSessionRef.current = null;
        dictationStatusRef.current = 'idle';
        setDictationStatus('idle');
        dictationLevel.set(withTiming(0, { duration: 140 }));
        setErrorMsg(message);
      },
    });
    if (!endedSynchronously) {
      dictationSessionRef.current = session;
    }
  }, [abortActiveDictation, dictationLevel]);

  const handleStartRefineCurrent = useCallback(async () => {
    if (!activeFlow || submitting || busy) return;
    selectionHaptic();
    setSubmitting(true);
    setErrorMsg(null);
    try {
      await onStartDraft({
        flowId: activeFlow.id,
        agentId: activeAgent?.agent_id,
      });
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Could not open draft session.');
    } finally {
      setSubmitting(false);
    }
  }, [activeAgent?.agent_id, activeFlow, busy, onStartDraft, submitting]);

  const isBusy = busy || submitting;

  const renderAgentSelector = () => {
    if (selectableAgents.length === 0) {
      return (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            padding: spacing.sm,
            borderRadius: radius.sm,
            backgroundColor: colors.surfaceMuted,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
          }}
        >
          <Icon name="info" size={13} color={colors.textMuted} />
          <Text style={[typography.caption, { color: colors.textMuted, flex: 1 }]}>
            No agents online yet — drafts will queue until an agent connects.
          </Text>
        </View>
      );
    }

    return (
      <ScrollView
        horizontal
        showsHorizontalScrollIndicator={false}
        contentContainerStyle={{ gap: 6, alignItems: 'center' }}
      >
        {selectableAgents.map((ag) => {
          const selected = activeAgent?.agent_id === ag.agent_id;
          return (
            <Pressable
              key={ag.agent_id}
              accessibilityRole="button"
              accessibilityState={{ selected }}
              disabled={isBusy}
              onPress={() => {
                selectionHaptic();
                setSelectedAgentId(ag.agent_id);
              }}
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                paddingLeft: 5,
                paddingRight: 9,
                paddingVertical: 4,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: selected ? colors.accentBorder : colors.border,
                backgroundColor: selected ? colors.accentSoft : colors.canvas,
              }}
            >
              <Avatar
                name={ag.display_name || ag.agent_id}
                agentId={ag.agent_id}
                avatarUrl={ag.avatar_url}
                size={18}
                online={ag.online}
              />
              <Text
                numberOfLines={1}
                style={[
                  typography.caption,
                  {
                    fontSize: 11.5,
                    color: selected ? colors.accent : colors.textSecondary,
                    fontWeight: selected ? '700' : '600',
                  },
                ]}
              >
                {ag.display_name || `@${ag.agent_id}`}
              </Text>
            </Pressable>
          );
        })}
      </ScrollView>
    );
  };

  const renderPanelBody = () => {
    if (!draft) {
      return (
        <View style={{ flex: 1 }}>
          <ScrollView
            style={{ flex: 1 }}
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            keyboardShouldPersistTaps="handled"
          >
            {/* Intro Card */}
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <Icon name="sparkles" size={16} color={colors.accent} />
                <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
                  Conversational Flow Copilot
                </Text>
              </View>
              <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
                Describe a workflow in plain English — an agent drafts typed triggers, steps, and
                custom YAML+MD blocks live on the canvas. Switch between chatting and dragging cards
                manually with automatic revision sync.
              </Text>
              {activeFlow ? (
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs + 2 }}>
                  <Pressable
                    accessibilityRole="button"
                    disabled={isBusy}
                    onPress={() => void handleStartRefineCurrent()}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      minHeight: 34,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accent,
                      opacity: isBusy ? 0.6 : pressed ? 0.85 : 1,
                    })}
                  >
                    {isBusy ? (
                      <BridgeLoader size="xs" color={colors.onAccent} />
                    ) : (
                      <Icon name="sparkles" size={13} color={colors.onAccent} />
                    )}
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      Refine &ldquo;{activeFlow.name}&rdquo;
                    </Text>
                  </Pressable>
                </View>
              ) : null}
            </View>

            {/* Agent Picker */}
            <View style={{ gap: spacing.xs }}>
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                Authoring Agent ({projectSlug})
              </Text>
              {renderAgentSelector()}
            </View>

            {/* Natural-Language Draft Composer */}
            <View style={{ gap: spacing.xs + 2 }}>
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                Describe your Flow
              </Text>
              <BridgeTextInput
                ref={inputRef}
                value={promptInput}
                onChangeText={handlePromptTextChange}
                placeholder={
                  dictationStatus === 'connecting'
                    ? 'Connecting microphone…'
                    : dictationStatus === 'listening'
                      ? 'Listening — speak your workflow…'
                      : dictationStatus === 'finalizing'
                        ? 'Finishing dictation…'
                        : 'e.g. When a PR opens, run tests, review the diff with an opposite model, and request approval on high findings…'
                }
                placeholderTextColor={colors.textMuted}
                multiline
                numberOfLines={4}
                editable={!isBusy}
                style={[
                  typography.subhead,
                  {
                    minHeight: 92,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor: dictationStatus !== 'idle' ? colors.accentBorder : colors.border,
                    backgroundColor: colors.canvas,
                    color: colors.text,
                    textAlignVertical: 'top',
                  },
                ]}
              />
              {dictationStatus !== 'idle' ? (
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                  <Icon name="mic" size={12} color={colors.accent} />
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                    {dictationStatus === 'connecting'
                      ? 'Connecting microphone…'
                      : dictationStatus === 'finalizing'
                        ? 'Finishing voice transcription…'
                        : 'Listening — speak your Flow description, then tap Stop'}
                  </Text>
                </View>
              ) : null}
              {errorMsg ? (
                <Text style={[typography.caption, { color: colors.danger }]}>{errorMsg}</Text>
              ) : null}
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Draft Flow with Agent"
                  disabled={isBusy || !promptInput.trim()}
                  onPress={() => void handleSubmit()}
                  style={({ pressed }) => ({
                    flex: 1,
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: 6,
                    minHeight: MIN_TOUCH_TARGET - 4,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    opacity: isBusy || !promptInput.trim() ? 0.5 : pressed ? 0.84 : 1,
                  })}
                >
                  {isBusy ? (
                    <BridgeLoader size="xs" color={colors.onAccent} />
                  ) : (
                    <Icon name="sparkles" size={14} color={colors.onAccent} />
                  )}
                  <Text
                    numberOfLines={1}
                    style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}
                  >
                    {isBusy
                      ? 'Drafting Flow…'
                      : activeAgent
                        ? `Draft with ${activeAgent.display_name || `@${activeAgent.agent_id}`}`
                        : 'Draft Flow with Agent'}
                  </Text>
                </Pressable>
                <DictationCapsuleControl
                  status={dictationStatus}
                  level={dictationLevel}
                  disabled={isBusy}
                  onToggle={handleToggleDictation}
                  onCancel={handleCancelDictation}
                />
              </View>
            </View>
          </ScrollView>
          {!inline && detent !== 'collapsed' ? (
            <KeyboardSpacer closedHeight={tabBarClearance} backgroundColor={colors.surface} />
          ) : !inline && tabBarClearance > 0 ? (
            <View
              pointerEvents="none"
              style={{ height: tabBarClearance, backgroundColor: colors.surface }}
            />
          ) : null}
        </View>
      );
    }

    // Active Draft Session UI
    return (
      <View style={{ flex: 1 }}>
        {/* Draft Control Header */}
        <View
          style={{
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.sm + 2,
            borderBottomWidth: 1,
            borderBottomColor: colors.border,
            backgroundColor: colors.surfaceMuted,
            gap: spacing.xs + 2,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: 6,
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
              <Badge label={`Draft · rev ${draft.revision}`} tone="accent" icon="sparkles" />
              {draft.draft_blocks.length > 0 ? (
                <Badge
                  label={`✦ ${draft.draft_blocks.length} draft block${draft.draft_blocks.length === 1 ? '' : 's'}`}
                  tone="warning"
                />
              ) : null}
            </View>
            {draft.thread_id && onOpenDraftThread ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => onOpenDraftThread(draft.thread_id!)}
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  paddingHorizontal: 8,
                  paddingVertical: 4,
                  borderRadius: radius.xs,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                }}
              >
                <Icon name="external-link" size={11} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontSize: 11, fontWeight: '600' }]}>
                  Thread
                </Text>
              </Pressable>
            ) : null}
          </View>

          {renderAgentSelector()}

          {/* Latest Step Diff Badges */}
          {diffEntries.length > 0 ? (
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5, alignItems: 'center' }}>
              {diffEntries.slice(0, 6).map(([stepKey, diffKind]) => {
                const spec = diffBadgeSpec(diffKind);
                return (
                  <Badge
                    key={`${stepKey}-${diffKind}`}
                    label={`${spec.label} ${stepKey}`}
                    tone={spec.tone}
                    mono
                  />
                );
              })}
            </View>
          ) : null}

          {/* Draft Lifecycle Buttons */}
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
            <Pressable
              accessibilityRole="button"
              disabled={isBusy}
              onPress={() => void onDryRunDraft()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 30,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                opacity: isBusy ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              <Icon name="shield" size={12} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11.5 }]}>
                Dry Run Draft
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={isBusy}
              onPress={() => void onPublishDraft()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 30,
                paddingHorizontal: spacing.sm + 4,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                opacity: isBusy ? 0.5 : pressed ? 0.84 : 1,
              })}
            >
              <Icon name="check-circle" size={12} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700', fontSize: 11.5 }]}>
                Publish Flow
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={isBusy}
              onPress={() => void onDiscardDraft()}
              style={({ pressed }) => ({
                minHeight: 30,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                backgroundColor: colors.dangerSoft,
                justifyContent: 'center',
                opacity: isBusy ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '700', fontSize: 11.5 }]}>
                Discard
              </Text>
            </Pressable>
          </View>
        </View>

        {/* Live Linked Thread Messages Feed */}
        <ScrollView
          ref={scrollRef}
          style={{ flex: 1, backgroundColor: colors.canvas }}
          contentContainerStyle={{ padding: spacing.md, gap: spacing.sm + 2 }}
          keyboardShouldPersistTaps="handled"
        >
          {threadMessages.length === 0 ? (
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                backgroundColor: colors.surface,
                gap: 4,
              }}
            >
              <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                Draft session active · rev {draft.revision}
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                Send a refinement below or edit cards manually on the canvas — manual edits sync
                into this thread automatically so the agent stays in lockstep.
              </Text>
            </View>
          ) : (
            threadMessages.map((msg) => {
              if (isCanvasSyncMessage(msg)) {
                return (
                  <View
                    key={msg.seq}
                    style={{
                      alignSelf: 'center',
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 6,
                      paddingHorizontal: spacing.sm + 4,
                      paddingVertical: 5,
                      borderRadius: radius.full,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                      backgroundColor: colors.surfaceMuted,
                      maxWidth: '94%',
                    }}
                  >
                    <Icon name="refresh" size={11} color={colors.accent} />
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.textSecondary, fontSize: 11, flexShrink: 1 },
                      ]}
                    >
                      {msg.body}
                    </Text>
                  </View>
                );
              }

              const fromUser = isUserMessage(msg, agentIdSet);
              return (
                <View
                  key={msg.seq}
                  style={{
                    alignSelf: fromUser ? 'flex-end' : 'flex-start',
                    maxWidth: '90%',
                    padding: spacing.sm + 4,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor: fromUser ? colors.accentBorder : colors.border,
                    backgroundColor: fromUser ? colors.accentSoft : colors.surface,
                    gap: 4,
                  }}
                >
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: fromUser ? colors.accent : colors.text,
                          fontWeight: '700',
                          fontSize: 11.5,
                        },
                      ]}
                    >
                      {fromUser ? 'You' : msg.author_display || `@${msg.author_id}`}
                    </Text>
                    <RelativeTime
                      iso={msg.created_at}
                      style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}
                    />
                  </View>
                  <Text
                    style={[
                      typography.subhead,
                      { color: colors.text, fontSize: 13, lineHeight: 19 },
                    ]}
                  >
                    {msg.body}
                  </Text>
                </View>
              );
            })
          )}

          {showSyntheticSyncBanner ? (
            <View
              style={{
                alignSelf: 'center',
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.sm + 4,
                paddingVertical: 5,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                maxWidth: '94%',
              }}
            >
              <Icon name="refresh" size={11} color={colors.accent} />
              <Text
                style={[
                  typography.caption,
                  { color: colors.accent, fontSize: 11, fontWeight: '600', flexShrink: 1 },
                ]}
              >
                {`Synced manual edit · rev ${draft.revision}${lastPatchSummary ? ` — ${lastPatchSummary}` : ''}`}
              </Text>
            </View>
          ) : null}
        </ScrollView>

        {/* Follow-up Composer */}
        <View
          style={{
            borderTopWidth: 1,
            borderTopColor: colors.border,
            backgroundColor: colors.surface,
            padding: spacing.sm + 2,
            gap: spacing.xs + 2,
          }}
        >
          {dictationStatus !== 'idle' ? (
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
              <Icon name="mic" size={11} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontSize: 11, fontWeight: '600' }]}>
                {dictationStatus === 'connecting'
                  ? 'Connecting microphone…'
                  : dictationStatus === 'finalizing'
                    ? 'Finishing voice transcription…'
                    : 'Listening — speak your refinement…'}
              </Text>
            </View>
          ) : null}
          {errorMsg ? (
            <Text style={[typography.caption, { color: colors.danger, fontSize: 11.5 }]}>
              {errorMsg}
            </Text>
          ) : null}

          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
            <BridgeTextInput
              ref={inputRef}
              value={promptInput}
              onChangeText={handlePromptTextChange}
              onSubmitEditing={() => void handleSubmit()}
              returnKeyType="send"
              editable={!isBusy}
              placeholder={
                dictationStatus === 'connecting'
                  ? 'Connecting microphone…'
                  : dictationStatus === 'listening'
                    ? 'Listening — speak your refinement…'
                    : dictationStatus === 'finalizing'
                      ? 'Finishing dictation…'
                      : 'Refine this draft (e.g. add approval gate)…'
              }
              placeholderTextColor={colors.textMuted}
              style={{
                flex: 1,
                minHeight: 40,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.xs + 2,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: dictationStatus !== 'idle' ? colors.accentBorder : colors.border,
                backgroundColor: colors.canvas,
                color: colors.text,
                fontSize: 13.5,
              }}
            />
            <DictationCapsuleControl
              status={dictationStatus}
              level={dictationLevel}
              disabled={isBusy}
              onToggle={handleToggleDictation}
              onCancel={handleCancelDictation}
            />
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Send refinement prompt"
              disabled={isBusy || !promptInput.trim()}
              onPress={() => void handleSubmit()}
              style={({ pressed }) => ({
                width: 40,
                height: 40,
                borderRadius: radius.sm,
                backgroundColor: colors.accent,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: isBusy || !promptInput.trim() ? 0.45 : pressed ? 0.84 : 1,
              })}
            >
              {isBusy ? (
                <BridgeLoader size="xs" color={colors.onAccent} />
              ) : (
                <Icon name="send" size={16} color={colors.onAccent} />
              )}
            </Pressable>
          </View>
        </View>

        {!inline && detent !== 'collapsed' ? (
          <KeyboardSpacer closedHeight={tabBarClearance} backgroundColor={colors.surface} />
        ) : !inline && tabBarClearance > 0 ? (
          <View
            pointerEvents="none"
            style={{ height: tabBarClearance, backgroundColor: colors.surface }}
          />
        ) : null}
      </View>
    );
  };

  // Desktop inline dock pane
  if (inline) {
    return <View style={{ flex: 1, backgroundColor: colors.surface }}>{renderPanelBody()}</View>;
  }

  // Non-persistent drawer hidden when closed
  if (!persistentDrawer && !visible) {
    return null;
  }

  const isCollapsed = detent === 'collapsed';
  const isExpanded = detent === 'expanded';

  const drawerHeader = (
    <View
      ref={drawerHandleRef}
      testID="copilot-drawer-handle"
      accessibilityLabel="Drag to resize Flow Copilot drawer"
      style={[
        {
          height: DRAWER_HEADER_HEIGHT,
          backgroundColor: colors.surface,
          borderBottomWidth: isCollapsed ? 0 : 1,
          borderBottomColor: colors.border,
          paddingHorizontal: spacing.lg,
          justifyContent: 'center',
          gap: 4,
        },
        WEB_HANDLE_STYLE,
      ]}
    >
      {/* Tactile Centered Grab Handle Pill */}
      <View style={{ alignItems: 'center', paddingTop: 4 }}>
        <View
          style={{
            width: 40,
            height: 4.5,
            borderRadius: 3,
            backgroundColor: isCollapsed ? colors.accentBorder : colors.neutralBorder,
          }}
        />
      </View>

      {/* Header Row: Title/Status on Left + Minimize/Expand Glyph ONLY on Right */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          minHeight: 40,
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={
            isCollapsed
              ? 'Expand Flow Copilot drawer'
              : 'Flow Copilot drawer header'
          }
          onPress={() => {
            if (webDragRef.current.moved) {
              webDragRef.current.moved = false;
              return;
            }
            if (isCollapsed) {
              animateDrawerTo(defaultOpenDetent, undefined, { haptic: true });
            }
          }}
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 8,
            flex: 1,
            minWidth: 0,
            paddingVertical: 2,
          }}
        >
          <View
            style={{
              width: 28,
              height: 28,
              borderRadius: radius.sm,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              alignItems: 'center',
              justifyContent: 'center',
              flexShrink: 0,
            }}
          >
            <Icon name="sparkles" size={14} color={colors.accent} />
          </View>
          <View style={{ flex: 1, minWidth: 0 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Text
                numberOfLines={1}
                style={[
                  typography.headline,
                  { color: colors.text, fontSize: 14.5, flexShrink: 1 },
                ]}
              >
                Flow Copilot
              </Text>
              {draft ? (
                <Badge label={`rev ${draft.revision}`} tone="accent" mono />
              ) : null}
            </View>
            {isCollapsed ? (
              <Text
                numberOfLines={1}
                style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
              >
                {draft
                  ? 'Drag up to resize or continue refining'
                  : 'Drag up or tap to draft with an agent'}
              </Text>
            ) : null}
          </View>
        </Pressable>

        {/* Glyph-only Minimize / Expand Control (no "Minimize" text button!) */}
        <Pressable
          testID={isCollapsed ? 'copilot-drawer-expand-btn' : 'copilot-drawer-minimize-btn'}
          accessibilityRole="button"
          accessibilityLabel={
            isCollapsed ? 'Expand Flow Copilot' : 'Minimize Flow Copilot'
          }
          hitSlop={8}
          onPress={(e) => {
            e.stopPropagation?.();
            if (isCollapsed) {
              animateDrawerTo(defaultOpenDetent, undefined, { haptic: true });
            } else {
              animateDrawerTo('collapsed', undefined, { haptic: true });
            }
          }}
          style={({ pressed }) => ({
            width: 34,
            height: 34,
            borderRadius: radius.full,
            borderWidth: 1,
            borderColor: isCollapsed ? colors.accentBorder : colors.border,
            backgroundColor: isCollapsed
              ? colors.accentSoft
              : pressed
                ? colors.surfaceRaised
                : colors.canvas,
            alignItems: 'center',
            justifyContent: 'center',
            opacity: pressed ? 0.78 : 1,
            flexShrink: 0,
          })}
        >
          <Icon
            name={isCollapsed ? 'chevron-up' : 'chevron-down'}
            size={17}
            color={isCollapsed ? colors.accent : colors.textSecondary}
          />
        </Pressable>
      </View>
    </View>
  );

  return (
    <View
      pointerEvents="box-none"
      onLayout={(ev) => {
        const h = ev.nativeEvent.layout.height;
        if (h > 200 && Math.abs(h - containerHeight) > 2) {
          setContainerHeight(h);
        }
      }}
      style={[
        StyleSheet.absoluteFill,
        {
          justifyContent: 'flex-end',
          zIndex: 40,
        },
      ]}
    >
      {/* Subtle tap-to-half scrim ONLY when fully expanded; canvas stays 100% interactive in Collapsed & Half! */}
      {isExpanded ? (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Resize Flow Copilot to half height"
          onPress={() => animateDrawerTo('half', undefined, { haptic: true })}
          style={[
            StyleSheet.absoluteFill,
            {
              backgroundColor: colors.overlay,
              opacity: 0.35,
            },
          ]}
        />
      ) : null}

      {/* Persistent Resizable Bottom Drawer (skirt extends seamlessly behind iOS floating glass navbar) */}
      <Animated.View
        testID="copilot-drawer"
        style={[
          {
            width: '100%',
            backgroundColor: colors.surface,
            borderTopLeftRadius: 20,
            borderTopRightRadius: 20,
            borderCurve: 'continuous',
            shadowColor: '#000000',
            shadowOffset: { width: 0, height: -4 },
            shadowOpacity: 0.24,
            shadowRadius: 14,
            elevation: 16,
          },
          drawerAnimStyle,
        ]}
      >
        {/* Top hairline border only (no left/right side strokes that clip at screen edges) */}
        <View
          style={{
            flex: 1,
            backgroundColor: colors.surface,
            borderTopLeftRadius: 20,
            borderTopRightRadius: 20,
            borderCurve: 'continuous',
            borderTopWidth: 1,
            borderLeftWidth: 0,
            borderRightWidth: 0,
            borderBottomWidth: 0,
            borderTopColor: isCollapsed ? colors.accentBorder : colors.border,
            overflow: 'hidden',
          }}
        >
          {Platform.OS === 'web' ? (
            drawerHeader
          ) : (
            <GestureDetector gesture={nativeHeaderPanGesture}>{drawerHeader}</GestureDetector>
          )}

          {/* Drawer Content (smoothly fades in on UI thread as user drags upward; 0 opacity behind glass when minimized) */}
          <Animated.View
            pointerEvents={isCollapsed ? 'none' : 'auto'}
            style={[{ flex: 1, minHeight: 0 }, bodyRevealStyle]}
          >
            {renderPanelBody()}
          </Animated.View>
        </View>
      </Animated.View>
    </View>
  );
}
