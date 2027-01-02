import * as Clipboard from 'expo-clipboard';
import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import {
  Gesture,
  GestureDetector,
  type GestureType,
} from 'react-native-gesture-handler';
import Animated, {
  Easing,
  LinearTransition,
  ReduceMotion,
  type SharedValue,
  useAnimatedStyle,
  useReducedMotion,
  useSharedValue,
  withRepeat,
  withSequence,
  withSpring,
  withTiming,
} from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { CopyIconButton } from '@/components/copy-button';
import { FlowStepConfigSheet } from '@/components/flows/flow-step-config-sheet';
import { Icon, type IconName } from '@/components/icon';
import { useTabBarBottomInset } from '@/components/tab-screen-frame';
import {
  FLOW_CATEGORY_META,
  FLOW_SIDE_EFFECT_META,
  FLOW_STATE_META,
  buildFlowGraphLayout,
  computeCopilotTabBarClearance,
  formatDurationMs,
  formatFlowBudgetSummary,
  formatLastEventSummary,
  getStepLanes,
  reorderTopLevelSteps,
  serializeFlowSpecToYaml,
  validateFlowSpec,
} from '@/lib/flows-helpers';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  FlowBlockDefinition,
  FlowBudgetExceededAction,
  FlowCategory,
  FlowDraft,
  FlowLastTriggerEvent,
  FlowLimits,
  FlowPatchOp,
  FlowRunSummary,
  FlowSpec,
  FlowStepDiffKind,
  FlowStepEvent,
  FlowStepSpec,
  FlowStepState,
  FlowStepTraceEntry,
  FlowUsageSummary,
  FlowValidationIssue,
} from '@/types/flows';

export interface FlowBuilderViewProps {
  projectSlug: string;
  spec: FlowSpec;
  blocks: FlowBlockDefinition[];
  draft?: FlowDraft | null;
  isReadOnlyBuiltin?: boolean;
  isDesktop: boolean;
  busy?: boolean;
  usage?: FlowUsageSummary | null;
  lastRealEvent?: FlowLastTriggerEvent | null;
  liveRun?: FlowRunSummary | null;
  liveEvents?: FlowStepEvent[];
  onApproveLiveRun?: (approved: boolean, note?: string) => Promise<void> | void;
  fixturesCount?: number;
  onOpenFixtures?: () => void;
  onExportPack?: () => void;
  onCopyShortcutLink?: () => void;
  onBack: () => void;
  onSpecChange: (nextSpec: FlowSpec, editSummary: string, ops?: FlowPatchOp[]) => void;
  onSaveFlow: () => Promise<void> | void;
  onDryRun: () => Promise<void> | void;
  onRunLive: () => Promise<void> | void;
  onDryRunWithLastEvent?: () => Promise<void> | void;
  onUpdateLimits?: (limits: FlowLimits) => void;
  onCloneBuiltin?: () => Promise<void> | void;
  onOpenAddBlock: (target: { index?: number; parentStepId?: string; laneKey?: string }) => void;
  onOpenBlockYaml: (block: FlowBlockDefinition) => void;
  onOpenCopilot: () => void;
  onPublishDraft?: () => Promise<void> | void;
  onDiscardDraft?: () => Promise<void> | void;
  onDryRunDraft?: () => Promise<void> | void;
  onDeleteFlow?: () => Promise<void> | void;
  renderCopilotDock?: () => React.ReactNode;
}

type BuilderCanvasMode = 'cards' | 'graph';
type DesktopDockTab = 'inspector' | 'copilot' | 'yaml';

const LIFT_SPRING = {
  duration: 240,
  dampingRatio: 0.85,
  reduceMotion: ReduceMotion.System,
};

const SHIFT_SPRING = {
  duration: 300,
  dampingRatio: 0.88,
  reduceMotion: ReduceMotion.System,
};

const SETTLE_SPRING = {
  duration: 320,
  dampingRatio: 1,
  overshootClamping: true,
  reduceMotion: ReduceMotion.System,
};

const COOLDOWN_PRESETS: Array<{ label: string; secs: number }> = [
  { label: 'Off', secs: 0 },
  { label: '60s', secs: 60 },
  { label: '5m', secs: 300 },
  { label: '30m', secs: 1800 },
  { label: '1h', secs: 3600 },
];

/**
 * 120fps Reanimated 4 UI-thread pulsing cyan glow overlay for live-executing step cards
 * and graph nodes (animates opacity only; respects ReduceMotion.System).
 */
function LiveStepGlowOverlay({
  borderRadius = radius.md,
  accentColor,
  softTintColor,
}: {
  borderRadius?: number;
  accentColor: string;
  softTintColor: string;
}) {
  const reducedMotion = Boolean(useReducedMotion());
  const pulse = useSharedValue(reducedMotion ? 0.65 : 0.3);

  useEffect(() => {
    if (reducedMotion) {
      pulse.set(0.65);
      return;
    }
    const ease = Easing.bezier(0.77, 0, 0.175, 1);
    pulse.set(
      withRepeat(
        withSequence(
          withTiming(1, { duration: 720, easing: ease, reduceMotion: ReduceMotion.System }),
          withTiming(0.28, { duration: 720, easing: ease, reduceMotion: ReduceMotion.System }),
        ),
        -1,
        false,
      ),
    );
  }, [pulse, reducedMotion]);

  const ringStyle = useAnimatedStyle(() => {
    'worklet';
    return { opacity: pulse.get() };
  }, [pulse]);

  const tintStyle = useAnimatedStyle(() => {
    'worklet';
    return { opacity: pulse.get() * 0.28 };
  }, [pulse]);

  const webGlowShadow =
    Platform.OS === 'web'
      ? ({ boxShadow: `0 0 18px -2px ${accentColor}` } as object)
      : undefined;

  return (
    <View
      pointerEvents="none"
      testID="live-step-glow"
      style={[StyleSheet.absoluteFill, { borderRadius, overflow: 'hidden' }]}
    >
      <Animated.View style={[StyleSheet.absoluteFill, { backgroundColor: softTintColor }, tintStyle]} />
      <Animated.View
        style={[
          StyleSheet.absoluteFill,
          {
            borderRadius,
            borderWidth: 2,
            borderColor: accentColor,
          },
          webGlowShadow,
          ringStyle,
        ]}
      />
    </View>
  );
}

/** Subtle 120fps pulsing indicator dot for the live execution banner. */
function LivePulseDot({ color }: { color: string }) {
  const reducedMotion = Boolean(useReducedMotion());
  const pulse = useSharedValue(1);

  useEffect(() => {
    if (reducedMotion) {
      pulse.set(1);
      return;
    }
    const ease = Easing.bezier(0.77, 0, 0.175, 1);
    pulse.set(
      withRepeat(
        withSequence(
          withTiming(0.35, { duration: 650, easing: ease, reduceMotion: ReduceMotion.System }),
          withTiming(1, { duration: 650, easing: ease, reduceMotion: ReduceMotion.System }),
        ),
        -1,
        false,
      ),
    );
  }, [pulse, reducedMotion]);

  const dotStyle = useAnimatedStyle(() => {
    'worklet';
    return {
      opacity: pulse.get(),
      transform: [{ scale: 0.9 + pulse.get() * 0.18 }],
    };
  }, [pulse]);

  return (
    <Animated.View
      style={[
        {
          width: 8,
          height: 8,
          borderRadius: 4,
          backgroundColor: color,
        },
        dotStyle,
      ]}
    />
  );
}

function summarizeLiveTraceEntries(event?: FlowStepEvent | null): FlowStepTraceEntry[] {
  if (!event || !Array.isArray(event.trace)) return [];
  return event.trace.filter(
    (entry): entry is FlowStepTraceEntry =>
      Boolean(entry && typeof entry === 'object' && typeof entry.title === 'string'),
  );
}

const BUDGET_ACTIONS: Array<{ key: FlowBudgetExceededAction; label: string; desc: string }> = [
  { key: 'skip', label: 'Skip', desc: 'Drop automated triggers quietly' },
  { key: 'pause', label: 'Pause', desc: 'Auto-disable Flow until re-enabled' },
  { key: 'fail', label: 'Fail', desc: 'Record a failed run alert' },
];

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function dragLiftHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium).catch(() => {});
  }
}

function dragSettleHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
  }
}

/**
 * UI-thread worklet mirror of `computeDragTargetIndex` for 120fps slot midpoint detection.
 */
function computeDragTargetIndexWorklet(
  fromIndex: number,
  translationY: number,
  itemHeights: readonly number[],
  gap: number,
): number {
  'worklet';
  const n = itemHeights.length;
  if (n <= 1) return 0;
  const clampedFrom = Math.max(0, Math.min(Math.trunc(fromIndex), n - 1));
  if (translationY === 0) return clampedFrom;

  const safeGap = gap >= 0 ? gap : 2;
  const heights: number[] = [];
  const starts: number[] = [];
  const centers: number[] = [];

  let cursor = 0;
  for (let i = 0; i < n; i += 1) {
    const rawH = itemHeights[i];
    const h = rawH > 0 ? rawH : 120;
    heights.push(h);
    starts.push(cursor);
    centers.push(cursor + h * 0.5);
    cursor += h + safeGap;
  }

  let target = clampedFrom;
  if (translationY > 0) {
    const draggedBottom = starts[clampedFrom] + heights[clampedFrom] + translationY;
    while (target < n - 1 && draggedBottom > centers[target + 1]) {
      target += 1;
    }
  } else {
    const draggedTop = starts[clampedFrom] + translationY;
    while (target > 0 && draggedTop < centers[target - 1]) {
      target -= 1;
    }
  }
  return target;
}

function resolveFlowIcon(raw?: string, category?: FlowCategory): IconName {
  switch (raw) {
    case 'now':
    case 'zap':
      return 'now';
    case 'code-branch':
    case 'git-branch':
    case 'git-pull-request':
    case 'flows':
      return 'code-branch';
    case 'terminal':
      return 'terminal';
    case 'sparkles':
    case 'scan-search':
      return 'sparkles';
    case 'shield':
      return 'shield';
    case 'clock':
      return 'clock';
    case 'bug':
      return 'bug';
    case 'layers':
      return 'layers';
    case 'bell':
      return 'bell';
    case 'lock':
      return 'lock';
    case 'file':
      return 'file';
    case 'message':
      return 'message';
    case 'check-circle':
      return 'check-circle';
    default: {
      const catIcon = category ? FLOW_CATEGORY_META[category]?.icon : undefined;
      if (
        catIcon === 'now' ||
        catIcon === 'code-branch' ||
        catIcon === 'terminal' ||
        catIcon === 'sparkles' ||
        catIcon === 'layers'
      ) {
        return catIcon;
      }
      return 'layers';
    }
  }
}

function updateStepInTree(
  steps: readonly FlowStepSpec[],
  stepId: string,
  patch: { name?: string; with?: Record<string, unknown> },
): FlowStepSpec[] {
  return steps.map((step) => {
    const nextStep: FlowStepSpec =
      step.id === stepId
        ? {
            ...step,
            ...(patch.name !== undefined ? { name: patch.name } : {}),
            ...(patch.with !== undefined ? { with: patch.with } : {}),
          }
        : { ...step };

    if (nextStep.branches) {
      const nextBranches: Record<string, FlowStepSpec[]> = {};
      for (const [k, children] of Object.entries(nextStep.branches)) {
        nextBranches[k] = updateStepInTree(children ?? [], stepId, patch);
      }
      nextStep.branches = nextBranches;
    }
    if (nextStep.cases) {
      const nextCases: Record<string, FlowStepSpec[]> = {};
      for (const [k, children] of Object.entries(nextStep.cases)) {
        nextCases[k] = updateStepInTree(children ?? [], stepId, patch);
      }
      nextStep.cases = nextCases;
    }
    if (nextStep.default) {
      nextStep.default = updateStepInTree(nextStep.default, stepId, patch);
    }
    if (nextStep.body) {
      nextStep.body = updateStepInTree(nextStep.body, stepId, patch);
    }
    if (nextStep.try) {
      nextStep.try = updateStepInTree(nextStep.try, stepId, patch);
    }
    if (nextStep.catch) {
      nextStep.catch = updateStepInTree(nextStep.catch, stepId, patch);
    }
    if (nextStep.finally) {
      nextStep.finally = updateStepInTree(nextStep.finally, stepId, patch);
    }
    return nextStep;
  });
}

function removeStepFromTree(steps: readonly FlowStepSpec[], stepId: string): FlowStepSpec[] {
  const out: FlowStepSpec[] = [];
  for (const step of steps) {
    if (step.id === stepId) continue;
    const nextStep: FlowStepSpec = { ...step };
    if (nextStep.branches) {
      const nextBranches: Record<string, FlowStepSpec[]> = {};
      for (const [k, children] of Object.entries(nextStep.branches)) {
        nextBranches[k] = removeStepFromTree(children ?? [], stepId);
      }
      nextStep.branches = nextBranches;
    }
    if (nextStep.cases) {
      const nextCases: Record<string, FlowStepSpec[]> = {};
      for (const [k, children] of Object.entries(nextStep.cases)) {
        nextCases[k] = removeStepFromTree(children ?? [], stepId);
      }
      nextStep.cases = nextCases;
    }
    if (nextStep.default) nextStep.default = removeStepFromTree(nextStep.default, stepId);
    if (nextStep.body) nextStep.body = removeStepFromTree(nextStep.body, stepId);
    if (nextStep.try) nextStep.try = removeStepFromTree(nextStep.try, stepId);
    if (nextStep.catch) nextStep.catch = removeStepFromTree(nextStep.catch, stepId);
    if (nextStep.finally) nextStep.finally = removeStepFromTree(nextStep.finally, stepId);
    out.push(nextStep);
  }
  return out;
}

function unwrapDraftBlock(entry: unknown): FlowBlockDefinition | null {
  if (!entry || typeof entry !== 'object') return null;
  const rec = entry as Record<string, unknown>;
  if (rec.definition && typeof rec.definition === 'object') {
    const def = rec.definition as FlowBlockDefinition;
    if (typeof rec.markdown === 'string' && !def.markdown) {
      return { ...def, markdown: rec.markdown };
    }
    return def;
  }
  if (typeof rec.id === 'string') return rec as unknown as FlowBlockDefinition;
  return null;
}

function extractDraftDiffMap(draft?: FlowDraft | null): Record<string, FlowStepDiffKind> | undefined {
  const lp = draft?.last_patch as
    | (Record<string, unknown> & { diff_step_ids?: Record<string, FlowStepDiffKind> })
    | null
    | undefined;
  if (!lp) return undefined;
  const out: Record<string, FlowStepDiffKind> = { ...(lp.diff_step_ids ?? {}) };
  if (Array.isArray(lp.added_steps)) {
    for (const id of lp.added_steps) {
      if (typeof id === 'string') out[id] = 'added';
    }
  }
  if (Array.isArray(lp.updated_steps)) {
    for (const id of lp.updated_steps) {
      if (typeof id === 'string' && !out[id]) out[id] = 'updated';
    }
  }
  if (Array.isArray(lp.moved_steps)) {
    for (const id of lp.moved_steps) {
      if (typeof id === 'string' && !out[id]) out[id] = 'updated';
    }
  }
  if (lp.trigger_or_meta_changed && !out.__trigger__) {
    out.__trigger__ = 'updated';
  }
  return Object.keys(out).length > 0 ? out : undefined;
}

function isCanvasPatchSource(draft?: FlowDraft | null): 'canvas' | 'agent' | null {
  const lp = draft?.last_patch as Record<string, unknown> | null | undefined;
  if (!lp) return null;
  if (lp.source === 'canvas' || lp.actor_kind === 'human' || lp.actor_kind === 'user_canvas') {
    return 'canvas';
  }
  if (lp.source === 'agent' || lp.actor_kind === 'agent') return 'agent';
  return null;
}

function diffBadgeProps(kind?: FlowStepDiffKind): {
  label: string;
  tone: 'success' | 'warning' | 'accent';
} | null {
  if (!kind) return null;
  if (kind === 'added') return { label: '+ Added', tone: 'success' };
  if (kind === 'updated') return { label: '~ Updated', tone: 'warning' };
  return { label: '✦ Draft Block', tone: 'accent' };
}

function formatParamValue(val: unknown): string {
  if (val === null || val === undefined) return '';
  if (typeof val === 'string') return val;
  if (typeof val === 'number' || typeof val === 'boolean') return String(val);
  if (Array.isArray(val)) return val.map((v) => String(v)).join(', ');
  try {
    return JSON.stringify(val);
  } catch {
    return String(val);
  }
}

interface DraggableStepSlotProps {
  index: number;
  enabled: boolean;
  reducedMotion: boolean;
  accentColor: string;
  parentScrollGesture?: GestureType;
  slotHeightsSV: SharedValue<number[]>;
  dragFromIdxSV: SharedValue<number>;
  dragToIdxSV: SharedValue<number>;
  dragTranslateYSV: SharedValue<number>;
  dragActiveHeightSV: SharedValue<number>;
  onMeasureHeight: (index: number, height: number) => void;
  onNativeDragStart: () => void;
  onNativeDragFinish: (fromIndex: number, toIndex: number) => void;
  children: React.ReactNode;
}

/**
 * 120fps UI-thread long-press-to-drag wrapper for top-level step cards on iOS/Android.
 * Only animates `transform` (translateY, scale) and `opacity` (lift border highlight).
 */
function DraggableStepSlot({
  index,
  enabled,
  reducedMotion,
  accentColor,
  parentScrollGesture,
  slotHeightsSV,
  dragFromIdxSV,
  dragToIdxSV,
  dragTranslateYSV,
  dragActiveHeightSV,
  onMeasureHeight,
  onNativeDragStart,
  onNativeDragFinish,
  children,
}: DraggableStepSlotProps) {
  const nativeDragEnabled = Platform.OS !== 'web' && enabled;

  const panGesture = useMemo(() => {
    let g = Gesture.Pan()
      .enabled(nativeDragEnabled)
      .activateAfterLongPress(240)
      .shouldCancelWhenOutside(false);

    if (parentScrollGesture) {
      g = g.blocksExternalGesture(parentScrollGesture);
    }

    return g
      .onStart(() => {
        const heights = slotHeightsSV.get();
        const myHeight = heights[index] && heights[index] > 0 ? heights[index] : 120;
        dragFromIdxSV.set(index);
        dragToIdxSV.set(index);
        dragTranslateYSV.set(0);
        dragActiveHeightSV.set(myHeight + 2);
        scheduleOnRN(dragLiftHaptic);
        scheduleOnRN(onNativeDragStart);
      })
      .onUpdate((e) => {
        if (dragFromIdxSV.get() !== index) return;
        dragTranslateYSV.set(e.translationY);
        const nextTarget = computeDragTargetIndexWorklet(
          index,
          e.translationY,
          slotHeightsSV.get(),
          2,
        );
        if (nextTarget !== dragToIdxSV.get()) {
          dragToIdxSV.set(nextTarget);
          scheduleOnRN(selectionHaptic);
        }
      })
      .onFinalize(() => {
        if (dragFromIdxSV.get() !== index) return;
        const from = dragFromIdxSV.get();
        const to = dragToIdxSV.get();
        dragFromIdxSV.set(-1);
        dragToIdxSV.set(-1);
        dragActiveHeightSV.set(0);
        dragTranslateYSV.set(withSpring(0, SETTLE_SPRING));
        scheduleOnRN(dragSettleHaptic);
        scheduleOnRN(onNativeDragFinish, from, to);
      });
  }, [
    dragActiveHeightSV,
    dragFromIdxSV,
    dragToIdxSV,
    dragTranslateYSV,
    index,
    nativeDragEnabled,
    onNativeDragFinish,
    onNativeDragStart,
    parentScrollGesture,
    slotHeightsSV,
  ]);

  const slotAnimStyle = useAnimatedStyle(() => {
    const activeFrom = dragFromIdxSV.get();
    const activeTo = dragToIdxSV.get();
    const activeH = dragActiveHeightSV.get();

    if (activeFrom === index) {
      return {
        zIndex: 50,
        transform: [
          { translateY: dragTranslateYSV.get() },
          { scale: withSpring(reducedMotion ? 1 : 1.03, LIFT_SPRING) },
        ],
      };
    }

    if (activeFrom !== -1 && activeH > 0) {
      let shiftY = 0;
      if (activeFrom < activeTo && index > activeFrom && index <= activeTo) {
        shiftY = -activeH;
      } else if (activeFrom > activeTo && index >= activeTo && index < activeFrom) {
        shiftY = activeH;
      }
      return {
        zIndex: 1,
        transform: [
          { translateY: withSpring(shiftY, SHIFT_SPRING) },
          { scale: withSpring(1, LIFT_SPRING) },
        ],
      };
    }

    return {
      zIndex: 1,
      transform: [
        { translateY: withSpring(0, SETTLE_SPRING) },
        { scale: withSpring(1, LIFT_SPRING) },
      ],
    };
  }, [dragActiveHeightSV, dragFromIdxSV, dragToIdxSV, dragTranslateYSV, index, reducedMotion]);

  const liftOverlayStyle = useAnimatedStyle(() => {
    const isLifted = dragFromIdxSV.get() === index;
    return {
      opacity: withSpring(isLifted ? 1 : 0, LIFT_SPRING),
    };
  }, [dragFromIdxSV, index]);

  const content = (
    <Animated.View
      layout={reducedMotion ? undefined : LinearTransition.springify().damping(22).stiffness(240)}
      onLayout={(ev) => {
        const h = ev.nativeEvent.layout.height;
        if (h > 0) onMeasureHeight(index, h);
      }}
      style={[{ position: 'relative' }, slotAnimStyle]}
    >
      {children}
      {/* Static pre-styled lift highlight overlay — animates opacity only (zero elevation/layout churn) */}
      <Animated.View
        pointerEvents="none"
        style={[
          StyleSheet.absoluteFill,
          {
            borderRadius: radius.md,
            borderWidth: 2,
            borderColor: accentColor,
            bottom: 34,
            shadowColor: accentColor,
            shadowOffset: { width: 0, height: 10 },
            shadowOpacity: 0.28,
            shadowRadius: 16,
          },
          liftOverlayStyle,
        ]}
      />
    </Animated.View>
  );

  if (!nativeDragEnabled) {
    return content;
  }

  return <GestureDetector gesture={panGesture}>{content}</GestureDetector>;
}

export interface FlowCardsCanvasProps {
  spec: FlowSpec;
  blocksById: ReadonlyMap<string, FlowBlockDefinition>;
  issuesByStep: ReadonlyMap<string, FlowValidationIssue[]>;
  selectedStepId: string | null;
  diffStepIds?: Record<string, FlowStepDiffKind>;
  stepStates?: Record<string, FlowStepState>;
  liveEventsByStep?: Record<string, FlowStepEvent>;
  isLiveRunActive?: boolean;
  isReadOnly?: boolean;
  parentScrollGesture?: GestureType;
  onNativeDragActiveChange?: (active: boolean) => void;
  onSelectStep: (stepId: string) => void;
  onOpenAddBlock?: (target: { index?: number; parentStepId?: string; laneKey?: string }) => void;
  onReorderTopLevel?: (fromIdx: number, toIdx: number) => void;
  onOpenCopilot?: () => void;
}

/**
 * Reusable Apple-Shortcuts stacked cards canvas used in both FlowBuilderView and FlowReplayInspector.
 */
export function FlowCardsCanvas({
  spec,
  blocksById,
  issuesByStep,
  selectedStepId,
  diffStepIds,
  stepStates,
  liveEventsByStep,
  isLiveRunActive = false,
  isReadOnly = false,
  parentScrollGesture,
  onNativeDragActiveChange,
  onSelectStep,
  onOpenAddBlock,
  onReorderTopLevel,
  onOpenCopilot,
}: FlowCardsCanvasProps) {
  const { colors, mode } = useAppTheme();
  const reducedMotion = Boolean(useReducedMotion());

  // Web HTML5 drag state
  const [draggingIdx, setDraggingIdx] = useState<number | null>(null);
  const [dropTargetIdx, setDropTargetIdx] = useState<number | null>(null);

  // Native Reanimated 4 UI-thread drag shared values
  const slotHeightsRef = useRef<number[]>([]);
  const slotHeightsSV = useSharedValue<number[]>([]);
  const dragFromIdxSV = useSharedValue(-1);
  const dragToIdxSV = useSharedValue(-1);
  const dragTranslateYSV = useSharedValue(0);
  const dragActiveHeightSV = useSharedValue(0);

  useEffect(() => {
    slotHeightsRef.current = slotHeightsRef.current.slice(0, spec.steps.length);
    slotHeightsSV.set([...slotHeightsRef.current]);
  }, [slotHeightsSV, spec.steps.length]);

  const handleMeasureSlotHeight = useCallback(
    (index: number, height: number) => {
      const prev = slotHeightsRef.current[index];
      if (prev !== undefined && Math.abs(prev - height) < 1) return;
      slotHeightsRef.current[index] = height;
      const next: number[] = [];
      for (let i = 0; i < spec.steps.length; i += 1) {
        next.push(slotHeightsRef.current[i] ?? 120);
      }
      slotHeightsSV.set(next);
    },
    [slotHeightsSV, spec.steps.length],
  );

  const handleNativeDragStart = useCallback(() => {
    onNativeDragActiveChange?.(true);
  }, [onNativeDragActiveChange]);

  const handleNativeDragFinish = useCallback(
    (fromIndex: number, toIndex: number) => {
      onNativeDragActiveChange?.(false);
      if (fromIndex >= 0 && toIndex >= 0 && fromIndex !== toIndex) {
        onReorderTopLevel?.(fromIndex, toIndex);
      }
    },
    [onNativeDragActiveChange, onReorderTopLevel],
  );

  const trigBlock = blocksById.get(spec.trigger.use);
  const trigCat: FlowCategory = trigBlock?.category ?? 'core';
  const trigColor =
    mode === 'light'
      ? (FLOW_CATEGORY_META[trigCat]?.light ?? colors.accent)
      : (FLOW_CATEGORY_META[trigCat]?.dark ?? colors.accent);
  const trigFirstOut = trigBlock ? Object.values(trigBlock.outputs ?? {})[0]?.type : undefined;
  const trigOutType = trigFirstOut ?? 'Event';
  const trigState = stepStates?.__trigger__;
  const trigDiff = diffBadgeProps(diffStepIds?.__trigger__);

  const renderParamPreview = (
    inputs: Record<string, unknown> | undefined,
    stepIssues: FlowValidationIssue[],
  ) => {
    const entries = Object.entries(inputs ?? {}).filter(
      ([, v]) => v !== '' && v !== undefined && v !== null,
    );
    if (entries.length === 0) return null;
    const errorFields = new Set(stepIssues.map((e) => e.field).filter(Boolean));

    return (
      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
        {entries.slice(0, 4).map(([k, v]) => {
          const text = formatParamValue(v);
          const hasMagic = text.includes('{{') || (k === 'condition' && text.includes('steps.'));
          const isBroken = errorFields.has(k);
          return (
            <View
              key={k}
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: 7,
                paddingVertical: 3,
                borderRadius: radius.xs,
                borderWidth: 1,
                borderColor: isBroken
                  ? colors.dangerBorder
                  : hasMagic
                    ? colors.accentBorder
                    : colors.borderSubtle,
                backgroundColor: isBroken
                  ? colors.dangerSoft
                  : hasMagic
                    ? colors.accentSoft
                    : colors.surfaceMuted,
                maxWidth: '100%',
              }}
            >
              <Text style={[typography.mono, { fontSize: 10.5, color: colors.textMuted }]}>
                {k}:
              </Text>
              {hasMagic ? (
                <Icon
                  name={isBroken ? 'alert' : 'now'}
                  size={10}
                  color={isBroken ? colors.danger : colors.accent}
                />
              ) : null}
              <Text
                numberOfLines={1}
                style={[
                  hasMagic ? typography.mono : typography.caption,
                  {
                    fontSize: 11,
                    color: isBroken
                      ? colors.danger
                      : hasMagic
                        ? colors.accent
                        : colors.textSecondary,
                    flexShrink: 1,
                    maxWidth: 220,
                  },
                ]}
              >
                {text}
              </Text>
            </View>
          );
        })}
        {entries.length > 4 ? (
          <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
            +{entries.length - 4} more
          </Text>
        ) : null}
      </View>
    );
  };

  const renderConnectorWire = (insertIdx: number, typeLabel: string) => {
    const isDropHere = !isReadOnly && dropTargetIdx === insertIdx && draggingIdx !== null;
    const webDropProps: Record<string, unknown> =
      Platform.OS === 'web' && !isReadOnly && onReorderTopLevel
        ? {
            onDragOver: (ev: { preventDefault?: () => void }) => {
              ev.preventDefault?.();
              setDropTargetIdx(insertIdx);
            },
            onDragLeave: () => {
              setDropTargetIdx((cur) => (cur === insertIdx ? null : cur));
            },
            onDrop: (ev: { preventDefault?: () => void }) => {
              ev.preventDefault?.();
              if (draggingIdx !== null) {
                const adjustedTarget =
                  draggingIdx < insertIdx ? Math.max(0, insertIdx - 1) : insertIdx;
                if (adjustedTarget !== draggingIdx) {
                  onReorderTopLevel(draggingIdx, adjustedTarget);
                }
              }
              setDraggingIdx(null);
              setDropTargetIdx(null);
            },
          }
        : {};

    return (
      <View
        {...(webDropProps as object)}
        style={{
          alignItems: 'center',
          justifyContent: 'center',
          paddingVertical: isDropHere ? 8 : 4,
          position: 'relative',
        }}
      >
        <View
          style={{
            position: 'absolute',
            top: 0,
            bottom: 0,
            width: 2,
            backgroundColor: isDropHere ? colors.accent : colors.border,
          }}
        />
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            paddingHorizontal: 8,
            paddingVertical: 3,
            borderRadius: radius.full,
            backgroundColor: isDropHere ? colors.accentSoft : colors.canvas,
            borderWidth: 1,
            borderColor: isDropHere ? colors.accent : colors.borderSubtle,
          }}
        >
          <Text
            numberOfLines={1}
            style={[
              typography.mono,
              { fontSize: 10.5, color: isDropHere ? colors.accent : colors.textMuted },
            ]}
          >
            {typeLabel}
          </Text>
          {!isReadOnly && onOpenAddBlock ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Insert block at position ${insertIdx + 1}`}
              onPress={() => {
                selectionHaptic();
                onOpenAddBlock({ index: insertIdx });
              }}
              style={({ pressed }) => ({
                width: 22,
                height: 22,
                borderRadius: 11,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: pressed ? colors.accent : colors.accentSoft,
                alignItems: 'center',
                justifyContent: 'center',
              })}
            >
              <Icon name="plus" size={12} color={colors.accent} />
            </Pressable>
          ) : null}
        </View>
      </View>
    );
  };

  const renderNestedStepCard = (step: FlowStepSpec, depth: number) => {
    const blk = blocksById.get(step.use);
    const cat: FlowCategory = blk?.category ?? 'logic';
    const catColor =
      mode === 'light'
        ? (FLOW_CATEGORY_META[cat]?.light ?? colors.accent)
        : (FLOW_CATEGORY_META[cat]?.dark ?? colors.accent);
    const se = FLOW_SIDE_EFFECT_META[blk?.side_effects ?? 'none'];
    const stepIssues = issuesByStep.get(step.id) ?? [];
    const st = stepStates?.[step.id];
    const stMeta = st ? FLOW_STATE_META[st] : null;
    const liveEv = liveEventsByStep?.[step.id];
    const isRunningLive = st === 'running' && isLiveRunActive;
    const liveTraces = summarizeLiveTraceEntries(liveEv);
    const diff = diffBadgeProps(diffStepIds?.[step.id]);
    const isSelected = selectedStepId === step.id;
    const childLanes = getStepLanes(step);

    return (
      <View
        key={step.id}
        style={{
          borderRadius: radius.sm + 2,
          borderWidth: isRunningLive ? 1.5 : 1,
          borderColor:
            stepIssues.length > 0 || st === 'failed'
              ? colors.dangerBorder
              : isSelected
                ? colors.accent
                : st === 'running'
                  ? colors.accent
                  : st === 'succeeded'
                    ? colors.successBorder
                    : st === 'waiting_approval'
                      ? colors.warningBorder
                      : colors.border,
          backgroundColor: colors.surface,
          overflow: 'hidden',
          position: 'relative',
        }}
      >
        {isRunningLive ? (
          <LiveStepGlowOverlay
            borderRadius={radius.sm + 2}
            accentColor={colors.accent}
            softTintColor={colors.accentSoft}
          />
        ) : null}
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`Configure nested step ${step.name}`}
          onPress={() => onSelectStep(step.id)}
          style={({ pressed }) => ({
            padding: spacing.sm + 2,
            gap: 6,
            backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
            opacity: st === 'skipped' ? 0.55 : 1,
          })}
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
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 7, flex: 1, minWidth: 140 }}>
              <View
                style={{
                  width: 24,
                  height: 24,
                  borderRadius: 6,
                  backgroundColor: `${catColor}22`,
                  borderWidth: 1,
                  borderColor: `${catColor}55`,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name={resolveFlowIcon(blk?.icon, cat)} size={12} color={catColor} />
              </View>
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                  {step.name}
                </Text>
                <Text numberOfLines={1} style={[typography.mono, { fontSize: 10, color: colors.textMuted }]}>
                  {step.id} · {step.use}
                </Text>
              </View>
            </View>

            <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 4 }}>
              {diff ? <Badge label={diff.label} tone={diff.tone} /> : null}
              {stMeta ? <Badge label={stMeta.label} tone={stMeta.tone} /> : null}
              <Badge label={se.label} tone={se.tone} />
            </View>
          </View>

          {renderParamPreview(step.with, stepIssues)}

          {stepIssues.length > 0 ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                padding: 6,
                borderRadius: radius.xs,
                backgroundColor: colors.dangerSoft,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
              }}
            >
              <Icon name="alert" size={12} color={colors.danger} />
              <Text style={[typography.caption, { color: colors.danger, fontSize: 11, flex: 1 }]}>
                {stepIssues[0]?.message}
              </Text>
            </View>
          ) : null}
        </Pressable>

        {isRunningLive || (st === 'failed' && liveEv?.error?.message) ? (
          <View
            testID={`live-trace-ticker-${step.id}`}
            style={{
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderTopWidth: 1,
              borderTopColor: st === 'failed' ? colors.dangerBorder : colors.accentBorder,
              backgroundColor: st === 'failed' ? colors.dangerSoft : colors.accentSoft,
              gap: 3,
            }}
          >
            {st === 'failed' && liveEv?.error?.message ? (
              <Text numberOfLines={2} style={[typography.caption, { color: colors.danger, fontSize: 11 }]}>
                {liveEv.error.message}
              </Text>
            ) : (
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <BridgeLoader size="xs" tone="accent" />
                <Text
                  numberOfLines={1}
                  style={[typography.mono, { fontSize: 10.5, color: colors.accent, flex: 1 }]}
                >
                  {liveTraces.length > 0
                    ? liveTraces[liveTraces.length - 1]?.title
                    : 'Executing step…'}
                </Text>
              </View>
            )}
          </View>
        ) : null}

        {childLanes.length > 0 && depth < 3 ? renderLanesContainer(step, depth + 1) : null}
      </View>
    );
  };

  const renderLanesContainer = (parentStep: FlowStepSpec, depth = 1) => {
    const lanes = getStepLanes(parentStep);
    if (lanes.length === 0) return null;

    return (
      <View
        style={{
          paddingHorizontal: spacing.sm + 2,
          paddingBottom: spacing.sm + 2,
          gap: spacing.sm,
        }}
      >
        {lanes.map((lane) => {
          const allSkipped =
            Boolean(stepStates) &&
            lane.steps.length > 0 &&
            lane.steps.every((ns) => stepStates?.[ns.id] === 'skipped');
          const laneAccent =
            lane.key === 'then' || lane.kind === 'try'
              ? colors.success
              : lane.key === 'else' || lane.kind === 'catch'
                ? colors.warning
                : colors.accent;

          return (
            <View
              key={`${parentStep.id}-${lane.key}`}
              style={{
                borderRadius: radius.sm + 2,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                borderLeftWidth: 3,
                borderLeftColor: laneAccent,
                backgroundColor: colors.surfaceMuted,
                padding: spacing.sm,
                gap: spacing.xs + 2,
                opacity: allSkipped ? 0.55 : 1,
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
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5, flex: 1, minWidth: 0 }}>
                  <Icon name="code-branch" size={12} color={laneAccent} />
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.text, fontWeight: '700', fontSize: 11.5 },
                    ]}
                  >
                    {lane.label}
                  </Text>
                  {allSkipped ? <Badge label="Skipped" tone="muted" /> : null}
                </View>

                {!isReadOnly && onOpenAddBlock ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`Add step to ${lane.label}`}
                    onPress={() => {
                      selectionHaptic();
                      onOpenAddBlock({ parentStepId: parentStep.id, laneKey: lane.key });
                    }}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 3,
                      paddingHorizontal: 7,
                      paddingVertical: 3,
                      borderRadius: radius.xs,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                    })}
                  >
                    <Icon name="plus" size={10} color={colors.accent} />
                    <Text style={[typography.caption, { color: colors.accent, fontSize: 10.5, fontWeight: '700' }]}>
                      Add
                    </Text>
                  </Pressable>
                ) : null}
              </View>

              {lane.steps.length === 0 ? (
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5, paddingLeft: 4 }]}>
                  No steps in {lane.label} lane yet.
                </Text>
              ) : (
                lane.steps.map((ns) => renderNestedStepCard(ns, depth))
              )}
            </View>
          );
        })}
      </View>
    );
  };

  return (
    <View style={{ maxWidth: 680, width: '100%', alignSelf: 'center', gap: 2 }}>
      {/* Trigger Card */}
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={`Configure trigger ${trigBlock?.name ?? spec.trigger.use}`}
        onPress={() => onSelectStep('__trigger__')}
        style={({ pressed }) => ({
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: selectedStepId === '__trigger__' || (trigState === 'running' && isLiveRunActive) ? 1.5 : 1,
          borderColor:
            selectedStepId === '__trigger__'
              ? colors.accent
              : trigState === 'failed'
                ? colors.dangerBorder
                : trigState === 'running'
                  ? colors.accent
                  : trigState === 'succeeded'
                    ? colors.successBorder
                    : colors.border,
          backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
          padding: spacing.md,
          gap: spacing.sm,
          position: 'relative',
          overflow: 'hidden',
        })}
      >
        {trigState === 'running' && isLiveRunActive ? (
          <LiveStepGlowOverlay
            borderRadius={radius.md}
            accentColor={colors.accent}
            softTintColor={colors.accentSoft}
          />
        ) : null}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs + 2,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm + 2, flex: 1, minWidth: 160 }}>
            <View
              style={{
                width: 34,
                height: 34,
                borderRadius: radius.sm + 1,
                backgroundColor: `${trigColor}22`,
                borderWidth: 1,
                borderColor: `${trigColor}55`,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name={resolveFlowIcon(trigBlock?.icon, trigCat)} size={16} color={trigColor} />
            </View>
            <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                <Badge label="WHEN" tone="accent" />
                <Text numberOfLines={1} style={[typography.headline, { color: colors.text, fontSize: 15, flexShrink: 1 }]}>
                  {trigBlock?.name ?? spec.trigger.use}
                </Text>
              </View>
              <Text numberOfLines={1} style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
                {spec.trigger.use}
              </Text>
            </View>
          </View>

          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
            {trigDiff ? <Badge label={trigDiff.label} tone={trigDiff.tone} /> : null}
            {trigState ? (
              <Badge
                label={FLOW_STATE_META[trigState].label}
                tone={FLOW_STATE_META[trigState].tone}
              />
            ) : null}
            {!isReadOnly ? <Icon name="chevron-right" size={14} color={colors.textMuted} /> : null}
          </View>
        </View>

        {renderParamPreview(spec.trigger.with, issuesByStep.get('__trigger__') ?? [])}
      </Pressable>

      {renderConnectorWire(0, trigOutType)}

      {/* Empty Canvas State */}
      {spec.steps.length === 0 ? (
        <View
          style={{
            padding: spacing.xl,
            borderRadius: radius.md,
            borderWidth: 1,
            borderStyle: 'dashed',
            borderColor: colors.border,
            backgroundColor: colors.surface,
            alignItems: 'center',
            gap: spacing.sm,
          }}
        >
          <Text style={[typography.headline, { color: colors.text }]}>Empty Workflow Canvas</Text>
          <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center', maxWidth: 320 }]}>
            Tap + above to add your first typed Action block, or describe your workflow in Flow Copilot.
          </Text>
          {!isReadOnly ? (
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs + 2, justifyContent: 'center' }}>
              {onOpenAddBlock ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={() => onOpenAddBlock({ index: 0 })}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    backgroundColor: colors.accentSoft,
                  }}
                >
                  <Icon name="plus" size={13} color={colors.accent} />
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                    Add Action Block
                  </Text>
                </Pressable>
              ) : null}
              {onOpenCopilot ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={onOpenCopilot}
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                  }}
                >
                  <Icon name="sparkles" size={13} color={colors.onAccent} />
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Draft with Agent
                  </Text>
                </Pressable>
              ) : null}
            </View>
          ) : null}
        </View>
      ) : null}

      {/* Top-Level Step Cards (Native 120fps Long-Press Drag + Web HTML5 Drag + ↑/↓ Controls) */}
      {spec.steps.map((step, idx) => {
        const blk = blocksById.get(step.use);
        const cat: FlowCategory = blk?.category ?? 'custom';
        const catColor =
          mode === 'light'
            ? (FLOW_CATEGORY_META[cat]?.light ?? colors.accent)
            : (FLOW_CATEGORY_META[cat]?.dark ?? colors.accent);
        const se = FLOW_SIDE_EFFECT_META[blk?.side_effects ?? 'none'];
        const stepIssues = issuesByStep.get(step.id) ?? [];
        const hasError = stepIssues.some((i) => i.severity === 'error');
        const st = stepStates?.[step.id];
        const stMeta = st ? FLOW_STATE_META[st] : null;
        const liveEv = liveEventsByStep?.[step.id];
        const isRunningLive = st === 'running' && isLiveRunActive;
        const liveTraces = summarizeLiveTraceEntries(liveEv);
        const diff = diffBadgeProps(diffStepIds?.[step.id]);
        const isSelected = selectedStepId === step.id;
        const firstOut = blk ? Object.values(blk.outputs ?? {})[0]?.type : undefined;
        const outType = firstOut ?? 'ok';
        const isDraggingThis = draggingIdx === idx;
        const canReorder = !isReadOnly && Boolean(onReorderTopLevel) && spec.steps.length > 1;

        const webDragProps: Record<string, unknown> =
          Platform.OS === 'web' && canReorder
            ? {
                draggable: true,
                onDragStart: () => setDraggingIdx(idx),
                onDragEnd: () => {
                  setDraggingIdx(null);
                  setDropTargetIdx(null);
                },
                onDragOver: (ev: { preventDefault?: () => void }) => {
                  ev.preventDefault?.();
                  setDropTargetIdx(idx);
                },
                onDrop: (ev: { preventDefault?: () => void }) => {
                  ev.preventDefault?.();
                  if (draggingIdx !== null && draggingIdx !== idx) {
                    onReorderTopLevel?.(draggingIdx, idx);
                  }
                  setDraggingIdx(null);
                  setDropTargetIdx(null);
                },
              }
            : {};

        return (
          <DraggableStepSlot
            key={step.id}
            index={idx}
            enabled={canReorder}
            reducedMotion={reducedMotion}
            accentColor={colors.accent}
            parentScrollGesture={parentScrollGesture}
            slotHeightsSV={slotHeightsSV}
            dragFromIdxSV={dragFromIdxSV}
            dragToIdxSV={dragToIdxSV}
            dragTranslateYSV={dragTranslateYSV}
            dragActiveHeightSV={dragActiveHeightSV}
            onMeasureHeight={handleMeasureSlotHeight}
            onNativeDragStart={handleNativeDragStart}
            onNativeDragFinish={handleNativeDragFinish}
          >
            <View
              {...(webDragProps as object)}
              style={{
                borderRadius: radius.md,
                borderCurve: 'continuous',
                borderWidth: isSelected || hasError || st === 'failed' || isRunningLive ? 1.5 : 1,
                borderColor:
                  hasError || st === 'failed'
                    ? colors.dangerBorder
                    : isSelected
                      ? colors.accent
                      : st === 'running'
                        ? colors.accent
                        : st === 'succeeded'
                          ? colors.successBorder
                          : st === 'waiting_approval'
                            ? colors.warningBorder
                            : colors.border,
                backgroundColor: colors.surface,
                overflow: 'hidden',
                opacity: isDraggingThis ? 0.55 : st === 'skipped' ? 0.55 : 1,
                position: 'relative',
              }}
            >
              {isRunningLive ? (
                <LiveStepGlowOverlay
                  borderRadius={radius.md}
                  accentColor={colors.accent}
                  softTintColor={colors.accentSoft}
                />
              ) : null}
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Configure step ${step.name}`}
                accessibilityHint={canReorder ? 'Long press and drag to reorder step' : undefined}
                onPress={() => onSelectStep(step.id)}
                style={({ pressed }) => ({
                  padding: spacing.md,
                  gap: spacing.sm,
                  backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                })}
              >
                {/* Step Card Header */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.xs + 2,
                  }}
                >
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm + 2, flex: 1, minWidth: 160 }}>
                    {canReorder ? (
                      <View
                        style={{
                          width: 18,
                          alignItems: 'center',
                          justifyContent: 'center',
                          opacity: 0.55,
                        }}
                      >
                        <Icon name="sort" size={13} color={colors.textMuted} />
                      </View>
                    ) : null}

                    <View
                      style={{
                        width: 34,
                        height: 34,
                        borderRadius: radius.sm + 1,
                        backgroundColor: `${catColor}22`,
                        borderWidth: 1,
                        borderColor: `${catColor}55`,
                        alignItems: 'center',
                        justifyContent: 'center',
                        flexShrink: 0,
                      }}
                    >
                      <Icon name={resolveFlowIcon(blk?.icon, cat)} size={16} color={catColor} />
                    </View>

                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
                        <Text
                          numberOfLines={1}
                          style={[typography.headline, { color: colors.text, fontSize: 15, flexShrink: 1 }]}
                        >
                          {step.name}
                        </Text>
                        {diff ? <Badge label={diff.label} tone={diff.tone} /> : null}
                        {stMeta ? <Badge label={stMeta.label} tone={stMeta.tone} /> : null}
                      </View>
                      <Text numberOfLines={1} style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
                        {step.id} · {step.use}
                      </Text>
                    </View>
                  </View>

                  {/* Accessible Reorder Controls (Mobile + Web) */}
                  {!isReadOnly && onReorderTopLevel ? (
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Move ${step.name} up`}
                        disabled={idx === 0}
                        onPress={(e) => {
                          e.stopPropagation?.();
                          selectionHaptic();
                          onReorderTopLevel(idx, idx - 1);
                        }}
                        style={({ pressed }) => ({
                          width: 30,
                          height: 30,
                          borderRadius: radius.xs,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                          alignItems: 'center',
                          justifyContent: 'center',
                          opacity: idx === 0 ? 0.35 : 1,
                        })}
                      >
                        <Icon name="chevron-up" size={14} color={colors.textSecondary} />
                      </Pressable>
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Move ${step.name} down`}
                        disabled={idx === spec.steps.length - 1}
                        onPress={(e) => {
                          e.stopPropagation?.();
                          selectionHaptic();
                          onReorderTopLevel(idx, idx + 1);
                        }}
                        style={({ pressed }) => ({
                          width: 30,
                          height: 30,
                          borderRadius: radius.xs,
                          borderWidth: 1,
                          borderColor: colors.border,
                          backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                          alignItems: 'center',
                          justifyContent: 'center',
                          opacity: idx === spec.steps.length - 1 ? 0.35 : 1,
                        })}
                      >
                        <Icon name="chevron-down" size={14} color={colors.textSecondary} />
                      </Pressable>
                    </View>
                  ) : null}
                </View>

                {/* Side-Effects & Dry-Run Mode Badges */}
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                  <Badge label={se.label} tone={se.tone} />
                  {blk?.dry_run?.mode ? (
                    <Badge label={`dry:${step.dry_run_override ?? blk.dry_run.mode}`} tone="muted" mono />
                  ) : null}
                  {hasError ? (
                    <Badge label="Broken Ref" tone="danger" icon="alert" />
                  ) : null}
                </View>

                {/* Inline Parameter & Magic Variable Pills */}
                {renderParamPreview(step.with, stepIssues)}
              </Pressable>

              {/* Live Streaming Trace / Tool-Call Ticker (active step or live failure) */}
              {isRunningLive || (st === 'failed' && liveEv?.error?.message) ? (
                <View
                  testID={`live-trace-ticker-${step.id}`}
                  style={{
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.xs + 3,
                    backgroundColor: st === 'failed' ? colors.dangerSoft : colors.accentSoft,
                    borderTopWidth: 1,
                    borderTopColor: st === 'failed' ? colors.dangerBorder : colors.accentBorder,
                    gap: 4,
                  }}
                >
                  {st === 'failed' && liveEv?.error?.message ? (
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                      <Icon name="alert" size={13} color={colors.danger} />
                      <Text
                        numberOfLines={2}
                        style={[typography.caption, { color: colors.danger, fontSize: 11.5, flex: 1 }]}
                      >
                        {liveEv.error.message}
                      </Text>
                    </View>
                  ) : (
                    <>
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: 6,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
                          <BridgeLoader size="xs" tone="accent" />
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.caption,
                              { color: colors.accent, fontWeight: '700', fontSize: 11.5, flexShrink: 1 },
                            ]}
                          >
                            {liveTraces.length > 0
                              ? liveTraces[liveTraces.length - 1]?.title
                              : 'Executing step…'}
                          </Text>
                        </View>
                        {liveTraces.length > 0 ? (
                          <Text style={[typography.mono, { fontSize: 10, color: colors.textMuted }]}>
                            {liveTraces.length} trace{liveTraces.length === 1 ? '' : 's'}
                          </Text>
                        ) : null}
                      </View>
                      {liveTraces.slice(-2).map((entry, tIdx) => (
                        <View
                          key={`${entry.ts ?? tIdx}-${entry.title}`}
                          style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}
                        >
                          <Text
                            style={[
                              typography.mono,
                              { fontSize: 10, color: colors.accent, fontWeight: '700' },
                            ]}
                          >
                            {entry.kind === 'tool_call' ? '› tool' : '›'}
                          </Text>
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.mono,
                              { fontSize: 10.5, color: colors.textSecondary, flex: 1 },
                            ]}
                          >
                            {entry.detail ? `${entry.title}: ${entry.detail}` : entry.title}
                          </Text>
                        </View>
                      ))}
                    </>
                  )}
                </View>
              ) : null}

              {/* Nested Control-Flow Visual Lanes */}
              {renderLanesContainer(step, 1)}

              {/* Live Broken-Reference / Validation Warning Banner */}
              {stepIssues.length > 0 ? (
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    gap: 6,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.sm,
                    backgroundColor: colors.dangerSoft,
                    borderTopWidth: 1,
                    borderTopColor: colors.dangerBorder,
                  }}
                >
                  <Icon name="alert" size={14} color={colors.danger} />
                  <View style={{ flex: 1, gap: 2 }}>
                    {stepIssues.map((issue, iIdx) => (
                      <Text
                        key={iIdx}
                        style={[typography.caption, { color: colors.danger, fontSize: 11.5, fontWeight: '600' }]}
                      >
                        {issue.message}
                      </Text>
                    ))}
                  </View>
                </View>
              ) : null}
            </View>

            {renderConnectorWire(idx + 1, outType)}
          </DraggableStepSlot>
        );
      })}
    </View>
  );
}

export interface FlowStateGraphCanvasProps {
  spec: FlowSpec;
  blocksById: ReadonlyMap<string, FlowBlockDefinition>;
  issuesByStep: ReadonlyMap<string, FlowValidationIssue[]>;
  selectedStepId: string | null;
  diffStepIds?: Record<string, FlowStepDiffKind>;
  stepStates?: Record<string, FlowStepState>;
  isLiveRunActive?: boolean;
  compact?: boolean;
  onSelectStep: (stepId: string) => void;
}

/**
 * Pure React Native cross-platform interactive State Graph view (iOS, Android, Web)
 * powered by `buildFlowGraphLayout` with orthogonal typed connector lines + arrow dots.
 */
export function FlowStateGraphCanvas({
  spec,
  blocksById,
  issuesByStep,
  selectedStepId,
  diffStepIds,
  stepStates,
  isLiveRunActive = false,
  compact = false,
  onSelectStep,
}: FlowStateGraphCanvasProps) {
  const { colors, mode } = useAppTheme();

  const layout = useMemo(
    () => buildFlowGraphLayout(spec, blocksById, { compact }),
    [blocksById, compact, spec],
  );

  const nodeById = useMemo(() => {
    const map = new Map(layout.nodes.map((n) => [n.id, n]));
    return map;
  }, [layout.nodes]);

  return (
    <ScrollView
      horizontal
      showsHorizontalScrollIndicator
      contentContainerStyle={{
        padding: spacing.md,
        minWidth: '100%',
        justifyContent: 'center',
      }}
    >
      <View
        style={{
          width: layout.width,
          height: layout.height,
          position: 'relative',
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          backgroundColor: colors.surfaceMuted,
        }}
      >
        {/* Directed Orthogonal Typed Edges */}
        {layout.edges.map((edge, idx) => {
          const from = nodeById.get(edge.from);
          const to = nodeById.get(edge.to);
          if (!from || !to) return null;

          const x1 = from.x + from.width / 2;
          const y1 = from.y + from.height;
          const x2 = to.x + to.width / 2;
          const y2 = to.y;
          const midY = Math.round((y1 + y2) / 2);

          const targetState = stepStates?.[to.id];
          const edgeColor =
            targetState === 'failed'
              ? colors.danger
              : targetState === 'succeeded' || targetState === 'running'
                ? colors.accent
                : targetState === 'waiting_approval'
                  ? colors.warning
                  : colors.border;

          const horizLeft = Math.min(x1, x2);
          const horizWidth = Math.abs(x2 - x1);
          const labelX = Math.round((x1 + x2) / 2);
          const labelY = midY;

          return (
            <React.Fragment key={`${edge.from}->${edge.to}-${idx}`}>
              {/* Top vertical stem */}
              <View
                pointerEvents="none"
                style={{
                  position: 'absolute',
                  left: x1 - 1,
                  top: y1,
                  width: 2,
                  height: Math.max(2, midY - y1),
                  backgroundColor: edgeColor,
                  opacity: targetState === 'skipped' ? 0.35 : 1,
                }}
              />
              {/* Horizontal elbow (when branching) */}
              {horizWidth > 1 ? (
                <View
                  pointerEvents="none"
                  style={{
                    position: 'absolute',
                    left: horizLeft,
                    top: midY - 1,
                    width: horizWidth + 2,
                    height: 2,
                    backgroundColor: edgeColor,
                    opacity: targetState === 'skipped' ? 0.35 : 1,
                  }}
                />
              ) : null}
              {/* Bottom vertical stem into target node */}
              <View
                pointerEvents="none"
                style={{
                  position: 'absolute',
                  left: x2 - 1,
                  top: midY,
                  width: 2,
                  height: Math.max(2, y2 - midY),
                  backgroundColor: edgeColor,
                  opacity: targetState === 'skipped' ? 0.35 : 1,
                }}
              />
              {/* Arrowhead dot at target port */}
              <View
                pointerEvents="none"
                style={{
                  position: 'absolute',
                  left: x2 - 4,
                  top: y2 - 4,
                  width: 8,
                  height: 8,
                  borderRadius: 4,
                  backgroundColor: edgeColor,
                }}
              />
              {/* Typed Edge Label Pill */}
              {edge.label ? (
                <View
                  pointerEvents="none"
                  style={{
                    position: 'absolute',
                    left: Math.max(4, labelX - 52),
                    top: labelY - 10,
                    width: 104,
                    alignItems: 'center',
                  }}
                >
                  <View
                    style={{
                      paddingHorizontal: 7,
                      paddingVertical: 2,
                      borderRadius: radius.full,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: edgeColor,
                    }}
                  >
                    <Text
                      numberOfLines={1}
                      style={[typography.mono, { fontSize: 9.5, color: colors.textSecondary }]}
                    >
                      {edge.label}
                    </Text>
                  </View>
                </View>
              ) : null}
            </React.Fragment>
          );
        })}

        {/* Positioned State Machine Nodes */}
        {layout.nodes.map((node) => {
          const blk = blocksById.get(node.block_id);
          const catColor =
            mode === 'light'
              ? (FLOW_CATEGORY_META[node.category]?.light ?? colors.accent)
              : (FLOW_CATEGORY_META[node.category]?.dark ?? colors.accent);
          const st = stepStates?.[node.id];
          const stMeta = st ? FLOW_STATE_META[st] : null;
          const isRunningLive = st === 'running' && isLiveRunActive;
          const hasErr = (issuesByStep.get(node.id) ?? []).some((i) => i.severity === 'error');
          const diff = diffBadgeProps(diffStepIds?.[node.id]);
          const isSelected = selectedStepId === node.id;

          return (
            <Pressable
              key={node.id}
              accessibilityRole="button"
              accessibilityLabel={`Select graph node ${node.title}`}
              onPress={() => onSelectStep(node.id)}
              style={({ pressed }) => ({
                position: 'absolute',
                left: node.x,
                top: node.y,
                width: node.width,
                height: node.height,
                borderRadius: radius.md,
                borderWidth: isSelected || hasErr || st === 'failed' || isRunningLive ? 1.5 : 1,
                borderColor:
                  hasErr || st === 'failed'
                    ? colors.dangerBorder
                    : isSelected
                      ? colors.accent
                      : st === 'running'
                        ? colors.accent
                        : st === 'succeeded'
                          ? colors.successBorder
                          : st === 'waiting_approval'
                            ? colors.warningBorder
                            : node.is_trigger
                              ? colors.accentBorder
                              : colors.border,
                backgroundColor: pressed ? colors.surfaceRaised : colors.surface,
                padding: spacing.sm + 1,
                justifyContent: 'space-between',
                opacity: st === 'skipped' ? 0.5 : 1,
                overflow: 'hidden',
              })}
            >
              {isRunningLive ? (
                <LiveStepGlowOverlay
                  borderRadius={radius.md}
                  accentColor={colors.accent}
                  softTintColor={colors.accentSoft}
                />
              ) : null}
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 7 }}>
                <View
                  style={{
                    width: 24,
                    height: 24,
                    borderRadius: 6,
                    backgroundColor: `${catColor}22`,
                    borderWidth: 1,
                    borderColor: `${catColor}55`,
                    alignItems: 'center',
                    justifyContent: 'center',
                    flexShrink: 0,
                  }}
                >
                  <Icon
                    name={resolveFlowIcon(blk?.icon, node.category)}
                    size={12}
                    color={catColor}
                  />
                </View>
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text
                    numberOfLines={1}
                    style={[typography.caption, { color: colors.text, fontWeight: '700', fontSize: 12 }]}
                  >
                    {node.title}
                  </Text>
                  <Text
                    numberOfLines={1}
                    style={[typography.mono, { fontSize: 10, color: colors.textMuted }]}
                  >
                    {node.block_id}
                  </Text>
                </View>
              </View>

              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 4,
                }}
              >
                <Text
                  numberOfLines={1}
                  style={[typography.mono, { fontSize: 9.5, color: colors.textMuted, flexShrink: 1 }]}
                >
                  {node.is_trigger ? 'TRIGGER' : node.id}
                </Text>
                {stMeta ? (
                  <Badge label={stMeta.label} tone={stMeta.tone} />
                ) : hasErr ? (
                  <Badge label="Ref Err" tone="danger" />
                ) : diff ? (
                  <Badge label={diff.label} tone={diff.tone} />
                ) : null}
              </View>
            </Pressable>
          );
        })}
      </View>
    </ScrollView>
  );
}

export function FlowBuilderView({
  projectSlug,
  spec,
  blocks,
  draft = null,
  isReadOnlyBuiltin = false,
  isDesktop,
  busy = false,
  usage = null,
  lastRealEvent = null,
  liveRun = null,
  liveEvents = [],
  onApproveLiveRun,
  fixturesCount = 0,
  onOpenFixtures,
  onExportPack,
  onCopyShortcutLink,
  onBack,
  onSpecChange,
  onSaveFlow,
  onDryRun,
  onRunLive,
  onDryRunWithLastEvent,
  onUpdateLimits,
  onCloneBuiltin,
  onOpenAddBlock,
  onOpenBlockYaml,
  onOpenCopilot,
  onPublishDraft,
  onDiscardDraft,
  onDryRunDraft,
  onDeleteFlow,
  renderCopilotDock,
}: FlowBuilderViewProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const tabBarInset = useTabBarBottomInset();
  const mobileBottomClearance = useMemo(
    () => Math.max(tabBarInset, computeCopilotTabBarClearance(Platform.OS, insets.bottom)) + 92,
    [insets.bottom, tabBarInset],
  );
  const [canvasMode, setCanvasMode] = useState<BuilderCanvasMode>('cards');
  const [selectedStepId, setSelectedStepId] = useState<string | null>(null);
  const [dockTab, setDockTab] = useState<DesktopDockTab>('inspector');
  const [yamlModalOpen, setYamlModalOpen] = useState(false);
  const [limitsModalOpen, setLimitsModalOpen] = useState(false);
  const [moreMenuOpen, setMoreMenuOpen] = useState(false);
  const [nativeDragActive, setNativeDragActive] = useState(false);
  const [renamingTitle, setRenamingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState(spec.name ?? '');
  const renamingTitleRef = useRef(false);
  const skipBlurCommitRef = useRef(false);
  const pendingMenuActionRef = useRef<(() => void) | null>(null);
  const [liveApprovalNote, setLiveApprovalNote] = useState('');
  const [approvingLive, setApprovingLive] = useState(false);
  const [shortcutCopied, setShortcutCopied] = useState(false);
  const shortcutCopiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (shortcutCopiedTimerRef.current) {
        clearTimeout(shortcutCopiedTimerRef.current);
      }
    };
  }, []);

  const isLiveRunActive = Boolean(
    liveRun &&
      (liveRun.status === 'running' ||
        liveRun.status === 'queued' ||
        liveRun.status === 'waiting_approval'),
  );

  const liveEventsByStep = useMemo(() => {
    const map: Record<string, FlowStepEvent> = {};
    for (const ev of liveEvents) {
      const existing = map[ev.step_id];
      if (!existing || ev.seq >= existing.seq) {
        map[ev.step_id] = ev;
      }
    }
    return map;
  }, [liveEvents]);

  const liveStepStates = useMemo(() => {
    if (!liveRun) return undefined;
    const map: Record<string, FlowStepState> = {};
    let hasRunning = false;
    for (const [stepId, ev] of Object.entries(liveEventsByStep)) {
      map[stepId] = ev.state;
      if (ev.state === 'running') hasRunning = true;
    }
    if (liveRun.status === 'running' && !hasRunning) {
      if (!map.__trigger__) {
        map.__trigger__ = 'running';
      } else {
        const nextPending = spec.steps.find((s) => !map[s.id]);
        if (nextPending) map[nextPending.id] = 'running';
      }
    }
    return map;
  }, [liveEventsByStep, liveRun, spec.steps]);

  const handleCopyShortcutLink = useCallback(() => {
    selectionHaptic();
    if (onCopyShortcutLink) {
      onCopyShortcutLink();
    } else if (spec.id) {
      const url = `bridge://flows/${encodeURIComponent(spec.id)}/run?project=${encodeURIComponent(projectSlug)}&autoRun=1`;
      void Clipboard.setStringAsync(url).catch(() => {});
    }
    setShortcutCopied(true);
    if (shortcutCopiedTimerRef.current) {
      clearTimeout(shortcutCopiedTimerRef.current);
    }
    shortcutCopiedTimerRef.current = setTimeout(() => {
      setShortcutCopied(false);
      shortcutCopiedTimerRef.current = null;
    }, 2000);
  }, [onCopyShortcutLink, projectSlug, spec.id]);

  const handleLiveApproval = useCallback(
    async (approved: boolean) => {
      if (!onApproveLiveRun || approvingLive) return;
      selectionHaptic();
      setApprovingLive(true);
      try {
        await onApproveLiveRun(approved, liveApprovalNote.trim() || undefined);
        setLiveApprovalNote('');
      } finally {
        setApprovingLive(false);
      }
    },
    [approvingLive, liveApprovalNote, onApproveLiveRun],
  );

  const closeMoreMenu = useCallback(() => {
    pendingMenuActionRef.current = null;
    setMoreMenuOpen(false);
  }, []);

  const runAfterMoreMenuClose = useCallback((action: () => void) => {
    if (Platform.OS === 'ios') {
      pendingMenuActionRef.current = action;
      setMoreMenuOpen(false);
    } else {
      setMoreMenuOpen(false);
      action();
    }
  }, []);

  // Limits modal form state
  const [maxRunsText, setMaxRunsText] = useState('');
  const [maxCostText, setMaxCostText] = useState('');
  const [cooldownText, setCooldownText] = useState('');
  const [exceededAction, setExceededAction] = useState<FlowBudgetExceededAction>('skip');

  const [draftEditCounts, setDraftEditCounts] = useState<{
    draftId: string | null;
    lastRev: number;
    agent: number;
    manual: number;
  }>({ draftId: null, lastRev: 0, agent: 0, manual: 0 });

  const canvasScrollGesture = useMemo(() => Gesture.Native(), []);

  const effectiveReadOnly = isReadOnlyBuiltin && !draft;

  const blocksById = useMemo(() => {
    const map = new Map<string, FlowBlockDefinition>();
    for (const b of blocks) map.set(b.id, b);
    for (const rawDb of draft?.draft_blocks ?? []) {
      const db = unwrapDraftBlock(rawDb);
      if (db) map.set(db.id, db);
    }
    return map;
  }, [blocks, draft?.draft_blocks]);

  const allBlocks = useMemo(() => Array.from(blocksById.values()), [blocksById]);

  const validationIssues = useMemo(
    () => validateFlowSpec(spec, blocksById),
    [blocksById, spec],
  );

  const issuesByStep = useMemo(() => {
    const map = new Map<string, FlowValidationIssue[]>();
    for (const issue of validationIssues) {
      const list = map.get(issue.step_id) ?? [];
      list.push(issue);
      map.set(issue.step_id, list);
    }
    return map;
  }, [validationIssues]);

  const errorCount = useMemo(
    () => validationIssues.filter((i) => i.severity === 'error').length,
    [validationIssues],
  );
  const issueCount = validationIssues.length;

  const serializedYaml = useMemo(
    () => serializeFlowSpecToYaml(spec, projectSlug),
    [projectSlug, spec],
  );

  const budgetSummary = useMemo(
    () => formatFlowBudgetSummary(spec.limits, usage),
    [spec.limits, usage],
  );

  const lastEventSummary = useMemo(
    () => formatLastEventSummary(lastRealEvent),
    [lastRealEvent],
  );

  const openLimitsModal = useCallback(() => {
    selectionHaptic();
    const cur = spec.limits ?? {};
    setMaxRunsText(
      cur.max_runs_per_day !== undefined && cur.max_runs_per_day !== null
        ? String(cur.max_runs_per_day)
        : '',
    );
    setMaxCostText(
      cur.max_daily_cost_usd !== undefined && cur.max_daily_cost_usd !== null
        ? String(cur.max_daily_cost_usd)
        : '',
    );
    setCooldownText(
      cur.cooldown_secs !== undefined && cur.cooldown_secs !== null
        ? String(cur.cooldown_secs)
        : '',
    );
    setExceededAction(cur.on_budget_exceeded ?? 'skip');
    setLimitsModalOpen(true);
  }, [spec.limits]);

  const handleSaveLimits = useCallback(() => {
    if (effectiveReadOnly) {
      setLimitsModalOpen(false);
      return;
    }
    const parsedRuns = maxRunsText.trim() ? Number.parseInt(maxRunsText.trim(), 10) : null;
    const parsedCost = maxCostText.trim() ? Number.parseFloat(maxCostText.trim()) : null;
    const parsedCooldown = cooldownText.trim() ? Number.parseInt(cooldownText.trim(), 10) : null;

    const nextLimits: FlowLimits = {
      ...(spec.limits ?? {}),
      max_runs_per_day:
        parsedRuns !== null && Number.isFinite(parsedRuns) && parsedRuns > 0 ? parsedRuns : null,
      max_daily_cost_usd:
        parsedCost !== null && Number.isFinite(parsedCost) && parsedCost > 0
          ? Math.round(parsedCost * 100) / 100
          : null,
      cooldown_secs:
        parsedCooldown !== null && Number.isFinite(parsedCooldown) && parsedCooldown > 0
          ? parsedCooldown
          : null,
      on_budget_exceeded: exceededAction,
    };

    setLimitsModalOpen(false);
    selectionHaptic();

    if (onUpdateLimits) {
      onUpdateLimits(nextLimits);
    } else {
      const nextSpec: FlowSpec = { ...spec, limits: nextLimits };
      onSpecChange(nextSpec, 'Updated budget & cooldown limits', [
        { op: 'set_meta', limits: nextLimits },
      ]);
    }
  }, [
    cooldownText,
    effectiveReadOnly,
    exceededAction,
    maxCostText,
    maxRunsText,
    onSpecChange,
    onUpdateLimits,
    spec,
  ]);

  const handleSelectStep = useCallback(
    (stepId: string) => {
      selectionHaptic();
      setSelectedStepId(stepId);
      if (isDesktop) {
        setDockTab('inspector');
      }
    },
    [isDesktop],
  );

  const handleReorderTopLevel = useCallback(
    (fromIdx: number, toIdx: number) => {
      if (effectiveReadOnly) return;
      const moved = spec.steps[fromIdx];
      if (!moved || fromIdx === toIdx) return;
      const nextSteps = reorderTopLevelSteps(spec.steps, fromIdx, toIdx);
      const nextSpec: FlowSpec = { ...spec, steps: nextSteps };
      const op: FlowPatchOp = {
        op: 'move_step',
        step_id: moved.id,
        to_index: toIdx,
      };
      onSpecChange(nextSpec, `Moved "${moved.name}" to position ${toIdx + 1}`, [op]);
    },
    [effectiveReadOnly, onSpecChange, spec],
  );

  const handleUpdateTrigger = useCallback(
    (withInputs: Record<string, unknown>) => {
      if (effectiveReadOnly) return;
      const nextSpec: FlowSpec = {
        ...spec,
        trigger: { ...spec.trigger, with: withInputs },
      };
      const op: FlowPatchOp = {
        op: 'set_trigger',
        use: spec.trigger.use,
        with: withInputs,
      };
      onSpecChange(nextSpec, `Updated trigger ${spec.trigger.use}`, [op]);
    },
    [effectiveReadOnly, onSpecChange, spec],
  );

  const handleUpdateStep = useCallback(
    (stepId: string, patch: { name?: string; with?: Record<string, unknown> }) => {
      if (effectiveReadOnly) return;
      const nextSteps = updateStepInTree(spec.steps, stepId, patch);
      const nextSpec: FlowSpec = { ...spec, steps: nextSteps };
      const op: FlowPatchOp = {
        op: 'update_step',
        step_id: stepId,
        ...(patch.name !== undefined ? { name: patch.name } : {}),
        ...(patch.with !== undefined ? { with: patch.with } : {}),
      };
      onSpecChange(nextSpec, `Updated step "${stepId}"`, [op]);
    },
    [effectiveReadOnly, onSpecChange, spec],
  );

  const handleDeleteStep = useCallback(
    (stepId: string) => {
      if (effectiveReadOnly) return;
      const nextSteps = removeStepFromTree(spec.steps, stepId);
      const nextSpec: FlowSpec = { ...spec, steps: nextSteps };
      const op: FlowPatchOp = { op: 'remove_step', step_id: stepId };
      setSelectedStepId((cur) => (cur === stepId ? null : cur));
      onSpecChange(nextSpec, `Removed step "${stepId}"`, [op]);
    },
    [effectiveReadOnly, onSpecChange, spec],
  );

  const handleOpenCopilotAction = useCallback(() => {
    selectionHaptic();
    if (isDesktop && renderCopilotDock) {
      setDockTab('copilot');
    } else {
      onOpenCopilot();
    }
  }, [isDesktop, onOpenCopilot, renderCopilotDock]);

  useEffect(() => {
    renamingTitleRef.current = false;
    setRenamingTitle(false);
    setTitleDraft(spec.name ?? '');
  }, [effectiveReadOnly, spec.id]);

  const startRenamingTitle = useCallback(() => {
    if (effectiveReadOnly) return;
    selectionHaptic();
    skipBlurCommitRef.current = false;
    renamingTitleRef.current = true;
    setTitleDraft(spec.name ?? '');
    setRenamingTitle(true);
  }, [effectiveReadOnly, spec.name]);

  const cancelTitleRename = useCallback(() => {
    skipBlurCommitRef.current = true;
    renamingTitleRef.current = false;
    setRenamingTitle(false);
    setTitleDraft(spec.name ?? '');
  }, [spec.name]);

  const commitTitleRename = useCallback(() => {
    if (!renamingTitleRef.current) return;
    if (skipBlurCommitRef.current) {
      skipBlurCommitRef.current = false;
      return;
    }
    renamingTitleRef.current = false;
    setRenamingTitle(false);
    const trimmed = titleDraft.trim();
    if (!trimmed || trimmed === (spec.name ?? '').trim()) {
      setTitleDraft(spec.name ?? '');
      return;
    }
    const nextSpec: FlowSpec = { ...spec, name: trimmed };
    onSpecChange(nextSpec, `Renamed flow to "${trimmed}"`, [{ op: 'set_meta', name: trimmed }]);
  }, [onSpecChange, spec, titleDraft]);

  const diffStepIds = useMemo(() => extractDraftDiffMap(draft), [draft]);
  const lastPatchSource = useMemo(() => isCanvasPatchSource(draft), [draft]);

  useEffect(() => {
    if (!draft) {
      setDraftEditCounts({ draftId: null, lastRev: 0, agent: 0, manual: 0 });
      return;
    }
    setDraftEditCounts((prev) => {
      if (prev.draftId !== draft.id) {
        return {
          draftId: draft.id,
          lastRev: draft.revision,
          agent: lastPatchSource === 'canvas' ? 0 : Math.max(1, draft.revision),
          manual: lastPatchSource === 'canvas' ? 1 : 0,
        };
      }
      if (draft.revision <= prev.lastRev) return prev;
      const delta = draft.revision - prev.lastRev;
      return {
        draftId: draft.id,
        lastRev: draft.revision,
        agent: prev.agent + (lastPatchSource === 'canvas' ? 0 : delta),
        manual: prev.manual + (lastPatchSource === 'canvas' ? delta : 0),
      };
    });
  }, [draft, lastPatchSource]);

  const budgetBtnColors =
    budgetSummary.tone === 'danger'
      ? { bg: colors.dangerSoft, bd: colors.dangerBorder, fg: colors.danger }
      : budgetSummary.tone === 'warning'
        ? { bg: colors.warningSoft, bd: colors.warningBorder, fg: colors.warning }
        : budgetSummary.tone === 'success'
          ? { bg: colors.successSoft, bd: colors.successBorder, fg: colors.success }
          : { bg: colors.canvas, bd: colors.border, fg: colors.textSecondary };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Top Builder Header Bar */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
          paddingHorizontal: spacing.lg,
          paddingVertical: spacing.sm + 2,
          gap: spacing.sm,
        }}
      >
        {/* Row 1: Back + Title + Validation Pill + Cards/Graph Toggle */}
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
              gap: spacing.sm,
              flex: 1,
              minWidth: 180,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Back to Flows"
              onPress={onBack}
              style={({ pressed }) => ({
                width: 34,
                height: 34,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                alignItems: 'center',
                justifyContent: 'center',
              })}
            >
              <Icon name="chevron-left" size={16} color={colors.text} />
            </Pressable>

            {!effectiveReadOnly && renamingTitle ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  flex: 1,
                  minWidth: 160,
                }}
              >
                <BridgeTextInput
                  testID="builder-rename-input"
                  accessibilityLabel="Workflow name"
                  value={titleDraft}
                  onChangeText={setTitleDraft}
                  autoFocus
                  selectTextOnFocus
                  returnKeyType="done"
                  onSubmitEditing={commitTitleRename}
                  onBlur={commitTitleRename}
                  onKeyPress={(ev) => {
                    if (ev.nativeEvent.key === 'Escape') {
                      cancelTitleRename();
                    }
                  }}
                  placeholder="Workflow name"
                  placeholderTextColor={colors.textMuted}
                  style={[
                    typography.headline,
                    {
                      flex: 1,
                      minWidth: 100,
                      minHeight: 34,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 4,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      backgroundColor: colors.canvas,
                      color: colors.text,
                      fontSize: 15,
                    },
                  ]}
                />
                <Pressable
                  testID="builder-rename-confirm-btn"
                  accessibilityRole="button"
                  accessibilityLabel="Confirm workflow rename"
                  onPressIn={() => {
                    skipBlurCommitRef.current = false;
                  }}
                  onPress={commitTitleRename}
                  style={({ pressed }) => ({
                    width: 30,
                    height: 30,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    alignItems: 'center',
                    justifyContent: 'center',
                    opacity: pressed ? 0.85 : 1,
                  })}
                >
                  <Icon name="check" size={14} color={colors.onAccent} />
                </Pressable>
                <Pressable
                  testID="builder-rename-cancel-btn"
                  accessibilityRole="button"
                  accessibilityLabel="Cancel workflow rename"
                  onPressIn={() => {
                    skipBlurCommitRef.current = true;
                  }}
                  onPress={cancelTitleRename}
                  style={({ pressed }) => ({
                    width: 30,
                    height: 30,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                    alignItems: 'center',
                    justifyContent: 'center',
                  })}
                >
                  <Icon name="close" size={13} color={colors.textSecondary} />
                </Pressable>
              </View>
            ) : !effectiveReadOnly ? (
              <Pressable
                testID="builder-title-rename-btn"
                accessibilityRole="button"
                accessibilityLabel={`Rename workflow ${spec.name || 'Untitled Flow'}`}
                onPress={startRenamingTitle}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  flexShrink: 1,
                  minWidth: 0,
                  paddingHorizontal: 6,
                  paddingVertical: 4,
                  marginHorizontal: -6,
                  borderRadius: radius.sm,
                  backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                })}
              >
                <Text
                  numberOfLines={1}
                  style={[typography.headline, { color: colors.text, flexShrink: 1 }]}
                >
                  {spec.name || 'Untitled Flow'}
                </Text>
                <Icon name="edit" size={13} color={colors.textMuted} />
              </Pressable>
            ) : (
              <Text
                numberOfLines={1}
                style={[typography.headline, { color: colors.text, flexShrink: 1 }]}
              >
                {spec.name || 'Untitled Flow'}
              </Text>
            )}

            {isReadOnlyBuiltin && !draft ? (
              <Badge label="Built-in" tone="neutral" icon="layers" />
            ) : null}

            {issueCount > 0 ? (
              <Badge
                label={`${issueCount} issue${issueCount === 1 ? '' : 's'}`}
                tone={errorCount > 0 ? 'danger' : 'warning'}
                icon="alert"
              />
            ) : (
              <Badge label="Valid" tone="success" icon="check-circle" />
            )}
          </View>

          {/* Cards <-> Graph Segmented Control */}
          <View
            accessibilityRole="tablist"
            style={{
              flexDirection: 'row',
              backgroundColor: colors.canvas,
              borderRadius: radius.sm + 2,
              borderWidth: 1,
              borderColor: colors.border,
              padding: 2,
              gap: 2,
            }}
          >
            {(['cards', 'graph'] as const).map((m) => {
              const active = canvasMode === m;
              return (
                <Pressable
                  key={m}
                  accessibilityRole="tab"
                  accessibilityState={{ selected: active }}
                  onPress={() => {
                    selectionHaptic();
                    setCanvasMode(m);
                  }}
                  style={{
                    paddingHorizontal: spacing.sm + 4,
                    minHeight: 30,
                    borderRadius: radius.xs + 1,
                    backgroundColor: active ? colors.accentSoft : 'transparent',
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : 'transparent',
                    alignItems: 'center',
                    justifyContent: 'center',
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
                    {m === 'cards' ? 'Cards' : 'Graph'}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        </View>

        {/* Row 2: Single-Row Compact Action Toolbar (zero wrap at 390px) */}
        <View
          testID="builder-action-toolbar"
          style={{
            flexDirection: 'row',
            flexWrap: 'nowrap',
            gap: 6,
            alignItems: 'center',
          }}
        >
          <Pressable
            accessibilityRole="button"
            disabled={busy}
            onPress={() => void onDryRun()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: 34,
              paddingHorizontal: 9,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              backgroundColor: colors.accentSoft,
              opacity: busy ? 0.55 : pressed ? 0.8 : 1,
              flexShrink: 0,
            })}
          >
            {busy ? (
              <BridgeLoader size="xs" color={colors.accent} />
            ) : (
              <Icon name="shield" size={12} color={colors.accent} />
            )}
            <Text
              numberOfLines={1}
              style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 12 }]}
            >
              Dry Run
            </Text>
          </Pressable>

          <Pressable
            accessibilityRole="button"
            disabled={busy}
            onPress={() => void onRunLive()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: 34,
              paddingHorizontal: 10,
              borderRadius: radius.sm,
              backgroundColor: colors.accent,
              opacity: busy ? 0.55 : pressed ? 0.85 : 1,
              flexShrink: 0,
            })}
          >
            <Icon name="play" size={11} color={colors.onAccent} />
            <Text
              numberOfLines={1}
              style={[typography.caption, { color: colors.onAccent, fontWeight: '700', fontSize: 12 }]}
            >
              Run
            </Text>
          </Pressable>

          {!effectiveReadOnly ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="+ Block"
              onPress={() => {
                selectionHaptic();
                onOpenAddBlock({ index: spec.steps.length });
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 34,
                paddingHorizontal: 9,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
                flexShrink: 0,
              })}
            >
              <Text
                numberOfLines={1}
                style={[typography.caption, { color: colors.text, fontWeight: '600', fontSize: 12 }]}
              >
                + Block
              </Text>
            </Pressable>
          ) : onCloneBuiltin ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Clone to My Flows"
              disabled={busy}
              onPress={() => void onCloneBuiltin()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 34,
                paddingHorizontal: 9,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                opacity: busy ? 0.55 : pressed ? 0.82 : 1,
                flexShrink: 0,
              })}
            >
              <Icon name="copy" size={12} color={colors.accent} />
              <Text
                numberOfLines={1}
                style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 12 }]}
              >
                Clone
              </Text>
            </Pressable>
          ) : null}

          {!draft && !effectiveReadOnly ? (
            <Pressable
              accessibilityRole="button"
              disabled={busy}
              onPress={() => void onSaveFlow()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 34,
                paddingHorizontal: 9,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.successBorder,
                backgroundColor: colors.successSoft,
                opacity: busy ? 0.55 : pressed ? 0.8 : 1,
                flexShrink: 0,
              })}
            >
              <Icon name="check" size={12} color={colors.success} />
              <Text
                numberOfLines={1}
                style={[typography.caption, { color: colors.success, fontWeight: '700', fontSize: 12 }]}
              >
                Save
              </Text>
            </Pressable>
          ) : null}

          <Pressable
            testID="builder-more-menu-btn"
            accessibilityRole="button"
            accessibilityLabel="More builder actions"
            onPress={() => {
              selectionHaptic();
              setMoreMenuOpen(true);
            }}
            style={({ pressed }) => ({
              width: 34,
              height: 34,
              marginLeft: 'auto',
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: moreMenuOpen ? colors.accentBorder : colors.border,
              backgroundColor: moreMenuOpen
                ? colors.accentSoft
                : pressed
                  ? colors.surfaceRaised
                  : colors.canvas,
              alignItems: 'center',
              justifyContent: 'center',
              flexShrink: 0,
              position: 'relative',
            })}
          >
            <Icon
              name="more"
              size={16}
              color={moreMenuOpen ? colors.accent : colors.textSecondary}
            />
            {budgetSummary.status !== 'ok' || budgetSummary.isCoolingDown ? (
              <View
                pointerEvents="none"
                style={{
                  position: 'absolute',
                  top: 5,
                  right: 5,
                  width: 6,
                  height: 6,
                  borderRadius: 3,
                  backgroundColor:
                    budgetSummary.status === 'exceeded' ? colors.danger : colors.warning,
                }}
              />
            ) : null}
          </Pressable>
        </View>
      </View>

      {/* Active Draft Ribbon */}
      {draft ? (
        <View
          style={{
            backgroundColor: colors.accentSoft,
            borderBottomWidth: 1,
            borderBottomColor: colors.accentBorder,
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.sm,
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
              gap: 6,
              flex: 1,
              minWidth: 180,
            }}
          >
            <Badge label={`Draft · rev ${draft.revision}`} tone="accent" icon="sparkles" />
            <Text style={[typography.caption, { color: colors.textSecondary, fontSize: 11.5 }]}>
              {draftEditCounts.agent} agent · {draftEditCounts.manual} manual
            </Text>
            {lastPatchSource ? (
              <Badge
                label={
                  lastPatchSource === 'canvas'
                    ? 'Synced manual edit'
                    : 'Agent updated'
                }
                tone="neutral"
              />
            ) : null}
            {draft.draft_blocks.length > 0 ? (
              <Badge
                label={`✦ ${draft.draft_blocks.length} draft block${draft.draft_blocks.length === 1 ? '' : 's'}`}
                tone="warning"
              />
            ) : null}
          </View>

          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6, alignItems: 'center' }}>
            {onDryRunDraft ? (
              <Pressable
                accessibilityRole="button"
                disabled={busy}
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
                  backgroundColor: colors.surface,
                  opacity: busy ? 0.5 : pressed ? 0.8 : 1,
                })}
              >
                <Icon name="shield" size={12} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11.5 }]}>
                  Dry Run Draft
                </Text>
              </Pressable>
            ) : null}
            {lastRealEvent && onDryRunWithLastEvent ? (
              <Pressable
                accessibilityRole="button"
                disabled={busy}
                onPress={() => {
                  selectionHaptic();
                  void onDryRunWithLastEvent();
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 30,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  backgroundColor: colors.surface,
                  opacity: busy ? 0.5 : pressed ? 0.8 : 1,
                })}
              >
                <Icon name="refresh" size={11} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 11.5 }]}>
                  w/ Last Event
                </Text>
              </Pressable>
            ) : null}
            {onPublishDraft ? (
              <Pressable
                accessibilityRole="button"
                disabled={busy}
                onPress={() => void onPublishDraft()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 30,
                  paddingHorizontal: spacing.sm + 4,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: busy ? 0.5 : pressed ? 0.85 : 1,
                })}
              >
                <Icon name="check-circle" size={12} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700', fontSize: 11.5 }]}>
                  Publish Flow
                </Text>
              </Pressable>
            ) : null}
            {onDiscardDraft ? (
              <Pressable
                accessibilityRole="button"
                disabled={busy}
                onPress={() => void onDiscardDraft()}
                style={({ pressed }) => ({
                  minHeight: 30,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  backgroundColor: colors.surface,
                  justifyContent: 'center',
                  opacity: busy ? 0.5 : pressed ? 0.8 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '700', fontSize: 11.5 }]}>
                  Discard
                </Text>
              </Pressable>
            ) : null}
          </View>
        </View>
      ) : null}

      {/* Live Canvas Execution Banner + Inline Approval Gate */}
      {liveRun ? (
        <View
          testID="builder-live-run-banner"
          style={{
            backgroundColor:
              liveRun.status === 'failed'
                ? colors.dangerSoft
                : liveRun.status === 'waiting_approval'
                  ? colors.warningSoft
                  : liveRun.status === 'succeeded' || liveRun.status === 'simulated'
                    ? colors.successSoft
                    : colors.accentSoft,
            borderBottomWidth: 1,
            borderBottomColor:
              liveRun.status === 'failed'
                ? colors.dangerBorder
                : liveRun.status === 'waiting_approval'
                  ? colors.warningBorder
                  : liveRun.status === 'succeeded' || liveRun.status === 'simulated'
                    ? colors.successBorder
                    : colors.accentBorder,
            paddingHorizontal: spacing.lg,
            paddingVertical: spacing.sm,
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs + 2,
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
              {isLiveRunActive ? (
                <LivePulseDot
                  color={
                    liveRun.status === 'waiting_approval' ? colors.warning : colors.accent
                  }
                />
              ) : null}
              <Badge
                label={FLOW_STATE_META[liveRun.status]?.label ?? liveRun.status}
                tone={FLOW_STATE_META[liveRun.status]?.tone ?? 'accent'}
              />
              {liveRun.is_dry_run ? (
                <Badge label="Dry Run" tone="accent" icon="shield" />
              ) : null}
              <Text style={[typography.mono, { fontSize: 11, color: colors.textSecondary }]}>
                {Object.keys(liveEventsByStep).filter((k) => k !== '__trigger__').length}/
                {Math.max(spec.steps.length, 1)} steps
                {liveRun.duration_ms > 0 ? ` · ${formatDurationMs(liveRun.duration_ms)}` : ''}
              </Text>
            </View>
            <Text style={[typography.mono, { fontSize: 10.5, color: colors.textMuted }]}>
              {liveRun.id}
            </Text>
          </View>

          {liveRun.status === 'waiting_approval' && onApproveLiveRun ? (
            <View
              testID="builder-live-approval-banner"
              style={{
                padding: spacing.sm + 2,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.warningBorder,
                backgroundColor: colors.surface,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <Icon name="shield" size={14} color={colors.warning} />
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700', flex: 1 }]}>
                  Approval Gate Paused — Approve to continue execution
                </Text>
              </View>
              <BridgeTextInput
                value={liveApprovalNote}
                onChangeText={setLiveApprovalNote}
                placeholder="Optional approval note…"
                placeholderTextColor={colors.textMuted}
                editable={!approvingLive}
                style={{
                  minHeight: 36,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  fontSize: 12.5,
                }}
              />
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs + 2 }}>
                <Pressable
                  testID="builder-live-approve-btn"
                  accessibilityRole="button"
                  disabled={approvingLive}
                  onPress={() => void handleLiveApproval(true)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.success,
                    opacity: approvingLive ? 0.55 : pressed ? 0.85 : 1,
                  })}
                >
                  {approvingLive ? (
                    <BridgeLoader size="xs" color={colors.onAccent} />
                  ) : (
                    <Icon name="check" size={13} color={colors.onAccent} />
                  )}
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Approve &amp; Resume
                  </Text>
                </Pressable>
                <Pressable
                  testID="builder-live-reject-btn"
                  accessibilityRole="button"
                  disabled={approvingLive}
                  onPress={() => void handleLiveApproval(false)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    backgroundColor: colors.dangerSoft,
                    opacity: approvingLive ? 0.55 : pressed ? 0.85 : 1,
                  })}
                >
                  <Icon name="close" size={13} color={colors.danger} />
                  <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
                    Reject
                  </Text>
                </Pressable>
              </View>
            </View>
          ) : null}
        </View>
      ) : null}

      {/* Main Split Workspace (Desktop) or Full-Width Canvas (Mobile) */}
      <View style={{ flex: 1, flexDirection: isDesktop ? 'row' : 'column' }}>
        <GestureDetector gesture={canvasScrollGesture}>
          <ScrollView
            style={{ flex: 1 }}
            scrollEnabled={!nativeDragActive}
            scrollIndicatorInsets={{ bottom: isDesktop ? 0 : tabBarInset }}
            contentContainerStyle={{
              padding: spacing.lg,
              paddingBottom: isDesktop ? spacing.xxl : mobileBottomClearance,
            }}
          >
            {canvasMode === 'cards' ? (
              <FlowCardsCanvas
                spec={spec}
                blocksById={blocksById}
                issuesByStep={issuesByStep}
                selectedStepId={selectedStepId}
                diffStepIds={diffStepIds}
                stepStates={liveStepStates}
                liveEventsByStep={liveEventsByStep}
                isLiveRunActive={isLiveRunActive}
                isReadOnly={effectiveReadOnly}
                parentScrollGesture={canvasScrollGesture}
                onNativeDragActiveChange={setNativeDragActive}
                onSelectStep={handleSelectStep}
                onOpenAddBlock={onOpenAddBlock}
                onReorderTopLevel={handleReorderTopLevel}
                onOpenCopilot={handleOpenCopilotAction}
              />
            ) : (
              <FlowStateGraphCanvas
                spec={spec}
                blocksById={blocksById}
                issuesByStep={issuesByStep}
                selectedStepId={selectedStepId}
                diffStepIds={diffStepIds}
                stepStates={liveStepStates}
                isLiveRunActive={isLiveRunActive}
                compact={!isDesktop}
                onSelectStep={handleSelectStep}
              />
            )}
          </ScrollView>
        </GestureDetector>

        {/* Desktop Docked Right Pane */}
        {isDesktop ? (
          <View
            style={{
              width: 396,
              borderLeftWidth: 1,
              borderLeftColor: colors.border,
              backgroundColor: colors.surface,
            }}
          >
            <View
              accessibilityRole="tablist"
              style={{
                flexDirection: 'row',
                padding: 6,
                gap: 4,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
                backgroundColor: colors.surfaceMuted,
              }}
            >
              {(
                [
                  { key: 'inspector', label: 'Inspector', icon: 'settings' },
                  { key: 'copilot', label: draft ? `Copilot r${draft.revision}` : 'Copilot', icon: 'sparkles' },
                  { key: 'yaml', label: 'YAML', icon: 'file' },
                ] as const
              ).map((t) => {
                const active = dockTab === t.key;
                return (
                  <Pressable
                    key={t.key}
                    accessibilityRole="tab"
                    accessibilityState={{ selected: active }}
                    onPress={() => {
                      selectionHaptic();
                      setDockTab(t.key);
                    }}
                    style={{
                      flex: 1,
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 5,
                      minHeight: 34,
                      borderRadius: radius.sm,
                      backgroundColor: active ? colors.accentSoft : 'transparent',
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : 'transparent',
                    }}
                  >
                    <Icon
                      name={t.icon}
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
                      {t.label}
                    </Text>
                  </Pressable>
                );
              })}
            </View>

            <View style={{ flex: 1 }}>
              {dockTab === 'copilot' && renderCopilotDock ? (
                renderCopilotDock()
              ) : dockTab === 'yaml' ? (
                <View style={{ flex: 1, padding: spacing.md, gap: spacing.sm }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                    }}
                  >
                    <Badge label="schema: bridge-flow/v1" tone="accent" mono />
                    <CopyIconButton text={serializedYaml} label="Copy Flow YAML" />
                  </View>
                  <ScrollView
                    style={{
                      flex: 1,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.codeBg,
                    }}
                    contentContainerStyle={{ padding: spacing.md }}
                  >
                    <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                      {serializedYaml}
                    </Text>
                  </ScrollView>
                </View>
              ) : (
                <FlowStepConfigSheet
                  visible
                  inline
                  spec={spec}
                  stepId={selectedStepId}
                  blocks={allBlocks}
                  isReadOnly={effectiveReadOnly}
                  onClose={() => setSelectedStepId(null)}
                  onUpdateTrigger={handleUpdateTrigger}
                  onUpdateStep={handleUpdateStep}
                  onDeleteStep={handleDeleteStep}
                  onOpenBlockYaml={onOpenBlockYaml}
                />
              )}
            </View>
          </View>
        ) : null}
      </View>

      {/* Mobile Step Config Bottom Sheet */}
      {!isDesktop ? (
        <FlowStepConfigSheet
          visible={selectedStepId !== null}
          spec={spec}
          stepId={selectedStepId}
          blocks={allBlocks}
          isReadOnly={effectiveReadOnly}
          onClose={() => setSelectedStepId(null)}
          onUpdateTrigger={handleUpdateTrigger}
          onUpdateStep={handleUpdateStep}
          onDeleteStep={handleDeleteStep}
          onOpenBlockYaml={onOpenBlockYaml}
        />
      ) : null}

      {/* Budget & Cooldown Limits Settings Modal */}
      <Modal
        visible={limitsModalOpen}
        transparent
        animationType="slide"
        onRequestClose={() => setLimitsModalOpen(false)}
      >
        <KeyboardAvoidingView
          behavior={Platform.OS === 'ios' ? 'padding' : undefined}
          style={{
            flex: 1,
            backgroundColor: colors.overlay,
            justifyContent: 'flex-end',
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close limits settings"
            onPress={() => setLimitsModalOpen(false)}
            style={{ flex: 1 }}
          />
          <View
            style={{
              maxHeight: '86%',
              backgroundColor: colors.surface,
              borderTopLeftRadius: radius.lg,
              borderTopRightRadius: radius.lg,
              borderTopWidth: 1,
              borderColor: colors.border,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                paddingHorizontal: spacing.lg,
                paddingVertical: spacing.md,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8, flex: 1, minWidth: 160 }}>
                <Icon name="shield" size={16} color={colors.accent} />
                <Text style={[typography.headline, { color: colors.text }]}>
                  Budget &amp; Cooldown Limits
                </Text>
              </View>
              <Pressable
                accessibilityRole="button"
                onPress={() => setLimitsModalOpen(false)}
                style={{
                  width: 32,
                  height: 32,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="close" size={14} color={colors.textSecondary} />
              </Pressable>
            </View>

            <ScrollView
              keyboardShouldPersistTaps="handled"
              contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            >
              {/* Live Usage Meter */}
              {usage ? (
                <View
                  style={{
                    padding: spacing.md,
                    borderRadius: radius.md,
                    borderWidth: 1,
                    borderColor:
                      budgetSummary.tone === 'danger'
                        ? colors.dangerBorder
                        : budgetSummary.tone === 'warning'
                          ? colors.warningBorder
                          : colors.border,
                    backgroundColor: colors.surfaceMuted,
                    gap: spacing.sm,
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
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                      Today&apos;s Live Usage (UTC)
                    </Text>
                    <Badge
                      label={
                        budgetSummary.status === 'exceeded'
                          ? 'Budget Exceeded'
                          : budgetSummary.status === 'warning'
                            ? 'Near Cap (≥80%)'
                            : budgetSummary.isCoolingDown
                              ? budgetSummary.cooldownLabel ?? 'Cooling Down'
                              : 'Within Budget'
                      }
                      tone={budgetSummary.tone}
                    />
                  </View>

                  <View style={{ gap: 6 }}>
                    {budgetSummary.runsLabel ? (
                      <View style={{ gap: 3 }}>
                        <Text style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary }]}>
                          Runs: {budgetSummary.runsLabel}
                        </Text>
                        {budgetSummary.runsRatio > 0 ? (
                          <View
                            style={{
                              height: 6,
                              borderRadius: 3,
                              backgroundColor: colors.border,
                              overflow: 'hidden',
                            }}
                          >
                            <View
                              style={{
                                height: '100%',
                                width: `${Math.min(100, Math.round(budgetSummary.runsRatio * 100))}%`,
                                backgroundColor:
                                  budgetSummary.runsRatio >= 1
                                    ? colors.danger
                                    : budgetSummary.runsRatio >= 0.8
                                      ? colors.warning
                                      : colors.success,
                              }}
                            />
                          </View>
                        ) : null}
                      </View>
                    ) : null}

                    {budgetSummary.costLabel ? (
                      <View style={{ gap: 3 }}>
                        <Text style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary }]}>
                          Spend: {budgetSummary.costLabel}
                        </Text>
                        {budgetSummary.costRatio > 0 ? (
                          <View
                            style={{
                              height: 6,
                              borderRadius: 3,
                              backgroundColor: colors.border,
                              overflow: 'hidden',
                            }}
                          >
                            <View
                              style={{
                                height: '100%',
                                width: `${Math.min(100, Math.round(budgetSummary.costRatio * 100))}%`,
                                backgroundColor:
                                  budgetSummary.costRatio >= 1
                                    ? colors.danger
                                    : budgetSummary.costRatio >= 0.8
                                      ? colors.warning
                                      : colors.success,
                              }}
                            />
                          </View>
                        ) : null}
                      </View>
                    ) : null}
                  </View>
                </View>
              ) : null}

              {/* Max Runs / Day */}
              <View style={{ gap: 5 }}>
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                  Max runs / day
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Automated live run limit per UTC day (dry runs never count against budget). Leave blank for unlimited.
                </Text>
                <BridgeTextInput
                  value={maxRunsText}
                  onChangeText={setMaxRunsText}
                  editable={!effectiveReadOnly}
                  keyboardType="numeric"
                  placeholder="e.g. 25"
                  placeholderTextColor={colors.textMuted}
                  style={[
                    typography.mono,
                    {
                      minHeight: 40,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.canvas,
                      color: colors.text,
                    },
                  ]}
                />
              </View>

              {/* Daily Cost Cap */}
              <View style={{ gap: 5 }}>
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                  Daily cost cap (USD)
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  Maximum estimated daily LLM spend across agentic &amp; hybrid steps.
                </Text>
                <BridgeTextInput
                  value={maxCostText}
                  onChangeText={setMaxCostText}
                  editable={!effectiveReadOnly}
                  keyboardType="decimal-pad"
                  placeholder="e.g. 5.00"
                  placeholderTextColor={colors.textMuted}
                  style={[
                    typography.mono,
                    {
                      minHeight: 40,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.canvas,
                      color: colors.text,
                    },
                  ]}
                />
              </View>

              {/* Cooldown Seconds */}
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                  Cooldown (seconds)
                </Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {COOLDOWN_PRESETS.map((preset) => {
                    const active =
                      (preset.secs === 0 && !cooldownText.trim()) ||
                      cooldownText.trim() === String(preset.secs);
                    return (
                      <Pressable
                        key={preset.label}
                        disabled={effectiveReadOnly}
                        onPress={() => {
                          selectionHaptic();
                          setCooldownText(preset.secs > 0 ? String(preset.secs) : '');
                        }}
                        style={{
                          paddingHorizontal: spacing.sm + 4,
                          paddingVertical: 5,
                          borderRadius: radius.full,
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
                              fontWeight: active ? '700' : '600',
                            },
                          ]}
                        >
                          {preset.label}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
                <BridgeTextInput
                  value={cooldownText}
                  onChangeText={setCooldownText}
                  editable={!effectiveReadOnly}
                  keyboardType="numeric"
                  placeholder="Seconds between automated runs (e.g. 60)"
                  placeholderTextColor={colors.textMuted}
                  style={[
                    typography.mono,
                    {
                      minHeight: 40,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.canvas,
                      color: colors.text,
                    },
                  ]}
                />
              </View>

              {/* On Budget Exceeded Policy */}
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                  When budget is exceeded
                </Text>
                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                  {BUDGET_ACTIONS.map((opt) => {
                    const active = exceededAction === opt.key;
                    return (
                      <Pressable
                        key={opt.key}
                        accessibilityRole="button"
                        accessibilityState={{ selected: active }}
                        disabled={effectiveReadOnly}
                        onPress={() => {
                          selectionHaptic();
                          setExceededAction(opt.key);
                        }}
                        style={{
                          flex: 1,
                          minWidth: 96,
                          padding: spacing.sm + 2,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : colors.border,
                          backgroundColor: active ? colors.accentSoft : colors.canvas,
                          gap: 2,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: active ? colors.accent : colors.text,
                              fontWeight: '700',
                            },
                          ]}
                        >
                          {opt.label}
                        </Text>
                        <Text style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}>
                          {opt.desc}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
              </View>

              {/* Footer Actions */}
              <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm, paddingTop: spacing.xs }}>
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setLimitsModalOpen(false)}
                  style={{
                    minHeight: MIN_TOUCH_TARGET - 6,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.canvas,
                    justifyContent: 'center',
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    {effectiveReadOnly ? 'Close' : 'Cancel'}
                  </Text>
                </Pressable>
                {!effectiveReadOnly ? (
                  <Pressable
                    accessibilityRole="button"
                    onPress={handleSaveLimits}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: MIN_TOUCH_TARGET - 6,
                      paddingHorizontal: spacing.lg,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accent,
                      opacity: pressed ? 0.85 : 1,
                    })}
                  >
                    <Icon name="check" size={13} color={colors.onAccent} />
                    <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                      Save Limits
                    </Text>
                  </Pressable>
                ) : null}
              </View>
            </ScrollView>
          </View>
        </KeyboardAvoidingView>
      </Modal>

      {/* Builder Overflow Actions Menu Modal (⋯) */}
      <Modal
        visible={moreMenuOpen}
        transparent
        animationType="fade"
        onRequestClose={closeMoreMenu}
        onDismiss={() => {
          const next = pendingMenuActionRef.current;
          pendingMenuActionRef.current = null;
          next?.();
        }}
      >
        <View
          style={{
            flex: 1,
            backgroundColor: colors.overlay,
            justifyContent: 'center',
            alignItems: 'center',
            padding: spacing.lg,
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close builder actions menu"
            onPress={closeMoreMenu}
            style={StyleSheet.absoluteFill}
          />
          <View
            testID="builder-more-menu"
            style={{
              width: '100%',
              maxWidth: 360,
              maxHeight: '84%',
              backgroundColor: colors.surface,
              borderRadius: radius.lg,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.border,
              padding: spacing.sm,
              gap: 4,
              shadowColor: '#000000',
              shadowOffset: { width: 0, height: 10 },
              shadowOpacity: 0.28,
              shadowRadius: 24,
              elevation: 18,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                paddingHorizontal: spacing.sm,
                paddingVertical: spacing.xs + 2,
                borderBottomWidth: 1,
                borderBottomColor: colors.borderSubtle,
                marginBottom: 2,
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                Workflow Actions
              </Text>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close menu"
                onPress={closeMoreMenu}
                style={{
                  width: 28,
                  height: 28,
                  borderRadius: radius.sm,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="close" size={14} color={colors.textSecondary} />
              </Pressable>
            </View>

            <ScrollView
              showsVerticalScrollIndicator={false}
              contentContainerStyle={{ gap: 4 }}
            >
              {/* Copilot */}
            <Pressable
              testID="builder-menu-copilot"
              accessibilityRole="button"
              onPress={() => {
                runAfterMoreMenuClose(handleOpenCopilotAction);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm + 2,
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: spacing.xs + 2,
                borderRadius: radius.md,
                backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
              })}
            >
              <View
                style={{
                  width: 32,
                  height: 32,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  backgroundColor: colors.accentSoft,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="sparkles" size={15} color={colors.accent} />
              </View>
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 14 }]}>
                  Copilot
                </Text>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {draft ? `Continue active draft · rev ${draft.revision}` : 'Draft or refine with an agent'}
                </Text>
              </View>
              <Icon name="chevron-right" size={14} color={colors.textMuted} />
            </Pressable>

            {/* YAML */}
            <Pressable
              testID="builder-menu-yaml"
              accessibilityRole="button"
              onPress={() => {
                selectionHaptic();
                runAfterMoreMenuClose(() => {
                  if (isDesktop) {
                    setDockTab('yaml');
                  } else {
                    setYamlModalOpen(true);
                  }
                });
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm + 2,
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: spacing.xs + 2,
                borderRadius: radius.md,
                backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
              })}
            >
              <View
                style={{
                  width: 32,
                  height: 32,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surfaceMuted,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon name="file" size={15} color={colors.textSecondary} />
              </View>
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 14 }]}>
                  YAML
                </Text>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  Inspect or copy bridge-flow/v1 definition
                </Text>
              </View>
              <Icon name="chevron-right" size={14} color={colors.textMuted} />
            </Pressable>

            {/* Limits & Budgets */}
            <Pressable
              testID="builder-menu-limits"
              accessibilityRole="button"
              onPress={() => {
                runAfterMoreMenuClose(openLimitsModal);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm + 2,
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: spacing.xs + 2,
                borderRadius: radius.md,
                backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
              })}
            >
              <View
                style={{
                  width: 32,
                  height: 32,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: budgetBtnColors.bd,
                  backgroundColor: budgetBtnColors.bg,
                  alignItems: 'center',
                  justifyContent: 'center',
                }}
              >
                <Icon
                  name={budgetSummary.isCoolingDown ? 'clock' : 'shield'}
                  size={15}
                  color={budgetBtnColors.fg}
                />
              </View>
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 14 }]}>
                  Limits &amp; Budgets
                </Text>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {budgetSummary.hasLimits || (usage && usage.runs_today > 0)
                    ? budgetSummary.compactLabel
                    : 'Daily run caps, cost limits & cooldown'}
                </Text>
              </View>
              {budgetSummary.status === 'exceeded' ? (
                <Badge label="Cap hit" tone="danger" />
              ) : budgetSummary.status === 'warning' || budgetSummary.isCoolingDown ? (
                <Badge label={budgetSummary.isCoolingDown ? 'Cooldown' : 'Near cap'} tone="warning" />
              ) : (
                <Icon name="chevron-right" size={14} color={colors.textMuted} />
              )}
            </Pressable>

            {/* Dry Run w/ Last Event */}
            {lastRealEvent && onDryRunWithLastEvent ? (
              <Pressable
                testID="builder-menu-dry-run-last-event"
                accessibilityRole="button"
                disabled={busy}
                onPress={() => {
                  selectionHaptic();
                  runAfterMoreMenuClose(() => {
                    void onDryRunWithLastEvent();
                  });
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm + 2,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: spacing.xs + 2,
                  borderRadius: radius.md,
                  backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                  opacity: busy ? 0.55 : 1,
                })}
              >
                <View
                  style={{
                    width: 32,
                    height: 32,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    backgroundColor: colors.accentSoft,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Icon name="refresh" size={15} color={colors.accent} />
                </View>
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 14 }]}>
                    Dry Run w/ Last Event
                  </Text>
                  <Text numberOfLines={1} style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
                    {lastEventSummary ?? lastRealEvent.run_id}
                  </Text>
                </View>
                <Icon name="chevron-right" size={14} color={colors.textMuted} />
              </Pressable>
            ) : null}

            {/* Test Fixtures */}
            {onOpenFixtures ? (
              <Pressable
                testID="builder-menu-fixtures"
                accessibilityRole="button"
                onPress={() => {
                  selectionHaptic();
                  runAfterMoreMenuClose(onOpenFixtures);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm + 2,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: spacing.xs + 2,
                  borderRadius: radius.md,
                  backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                })}
              >
                <View
                  style={{
                    width: 32,
                    height: 32,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    backgroundColor: colors.accentSoft,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Icon name="pin" size={15} color={colors.accent} />
                </View>
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 14 }]}>
                    Test Fixtures
                  </Text>
                  <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                    {fixturesCount > 0
                      ? `${fixturesCount} pinned real-event fixture${fixturesCount === 1 ? '' : 's'}`
                      : 'Run & manage pinned test fixtures'}
                  </Text>
                </View>
                {fixturesCount > 0 ? (
                  <Badge label={String(fixturesCount)} tone="accent" mono />
                ) : (
                  <Icon name="chevron-right" size={14} color={colors.textMuted} />
                )}
              </Pressable>
            ) : null}

            {/* Export Pack */}
            {onExportPack ? (
              <Pressable
                testID="builder-menu-export-pack"
                accessibilityRole="button"
                onPress={() => {
                  selectionHaptic();
                  runAfterMoreMenuClose(onExportPack);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm + 2,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: spacing.xs + 2,
                  borderRadius: radius.md,
                  backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                })}
              >
                <View
                  style={{
                    width: 32,
                    height: 32,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.surfaceMuted,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Icon name="share" size={15} color={colors.textSecondary} />
                </View>
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 14 }]}>
                    Export Pack
                  </Text>
                  <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                    Share .bridge/flows/ bundle + custom blocks
                  </Text>
                </View>
                <Icon name="chevron-right" size={14} color={colors.textMuted} />
              </Pressable>
            ) : null}

            {/* Copy Shortcut Link (bridge://flows/<id>/run) */}
            {spec.id ? (
              <Pressable
                testID="builder-menu-copy-shortcut"
                accessibilityRole="button"
                onPress={() => {
                  runAfterMoreMenuClose(handleCopyShortcutLink);
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm + 2,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingHorizontal: spacing.sm + 2,
                  paddingVertical: spacing.xs + 2,
                  borderRadius: radius.md,
                  backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
                })}
              >
                <View
                  style={{
                    width: 32,
                    height: 32,
                    borderRadius: radius.sm,
                    borderWidth: 1,
                    borderColor: shortcutCopied ? colors.successBorder : colors.border,
                    backgroundColor: shortcutCopied ? colors.successSoft : colors.surfaceMuted,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Icon
                    name={shortcutCopied ? 'check' : 'link'}
                    size={15}
                    color={shortcutCopied ? colors.success : colors.textSecondary}
                  />
                </View>
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 14 }]}>
                    {shortcutCopied ? 'Shortcut Link Copied' : 'Copy Shortcut Link'}
                  </Text>
                  <Text numberOfLines={1} style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}>
                    bridge://flows/{spec.id}/run
                  </Text>
                </View>
                <Icon name="copy" size={13} color={colors.textMuted} />
              </Pressable>
            ) : null}

            {/* Destructive: Delete Workflow (User Flows & Drafts only; omitted on Read-Only Built-ins) */}
            {!effectiveReadOnly && (onDeleteFlow || (draft && onDiscardDraft)) ? (
              <>
                <View
                  style={{
                    height: 1,
                    backgroundColor: colors.borderSubtle,
                    marginVertical: 4,
                    marginHorizontal: spacing.xs,
                  }}
                />
                <Pressable
                  testID="builder-menu-delete-flow"
                  accessibilityRole="button"
                  disabled={busy}
                  onPress={() => {
                    selectionHaptic();
                    runAfterMoreMenuClose(() => {
                      if (onDeleteFlow) {
                        void onDeleteFlow();
                      } else if (draft && onDiscardDraft) {
                        void onDiscardDraft();
                      }
                    });
                  }}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.sm + 2,
                    minHeight: MIN_TOUCH_TARGET,
                    paddingHorizontal: spacing.sm + 2,
                    paddingVertical: spacing.xs + 2,
                    borderRadius: radius.md,
                    backgroundColor: pressed ? colors.dangerSoft : 'transparent',
                    opacity: busy ? 0.55 : 1,
                  })}
                >
                  <View
                    style={{
                      width: 32,
                      height: 32,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                      backgroundColor: colors.dangerSoft,
                      alignItems: 'center',
                      justifyContent: 'center',
                    }}
                  >
                    <Icon name="trash" size={15} color={colors.danger} />
                  </View>
                  <View style={{ flex: 1, minWidth: 0 }}>
                    <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600', fontSize: 14 }]}>
                      Delete Workflow
                    </Text>
                    <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                      {draft ? 'Discard active draft and exit' : 'Permanently delete this workflow'}
                    </Text>
                  </View>
                </Pressable>
              </>
            ) : null}
            </ScrollView>
          </View>
        </View>
      </Modal>

      {/* Live YAML Inspector Modal (Mobile & Quick Inspect) */}
      <Modal
        visible={yamlModalOpen}
        transparent
        animationType="slide"
        onRequestClose={() => setYamlModalOpen(false)}
      >
        <View
          style={{
            flex: 1,
            backgroundColor: colors.overlay,
            justifyContent: 'flex-end',
          }}
        >
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close YAML modal"
            onPress={() => setYamlModalOpen(false)}
            style={{ flex: 1 }}
          />
          <View
            style={{
              maxHeight: '84%',
              backgroundColor: colors.surface,
              borderTopLeftRadius: radius.lg,
              borderTopRightRadius: radius.lg,
              borderTopWidth: 1,
              borderColor: colors.border,
              overflow: 'hidden',
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                paddingHorizontal: spacing.lg,
                paddingVertical: spacing.md,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8, flex: 1 }}>
                <Icon name="file" size={16} color={colors.accent} />
                <Text style={[typography.headline, { color: colors.text }]}>
                  Flow YAML
                </Text>
                <Badge label="bridge-flow/v1" tone="accent" mono />
              </View>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs + 2 }}>
                <CopyIconButton text={serializedYaml} label="Copy Flow YAML" />
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setYamlModalOpen(false)}
                  style={{
                    minHeight: MIN_TOUCH_TARGET - 10,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Done
                  </Text>
                </Pressable>
              </View>
            </View>
            <ScrollView
              style={{ backgroundColor: colors.codeBg }}
              contentContainerStyle={{ padding: spacing.lg }}
            >
              <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                {serializedYaml}
              </Text>
            </ScrollView>
          </View>
        </View>
      </Modal>
    </View>
  );
}
