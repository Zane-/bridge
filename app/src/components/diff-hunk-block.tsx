import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Platform, Pressable, ScrollView, Text, View } from 'react-native';
import { Gesture, GestureDetector, type GestureType } from 'react-native-gesture-handler';
import { useSharedValue } from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';

import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import type { DraftFindingItem } from '@/components/pr-review-composer';
import { RichText } from '@/components/rich-text';
import type { AnchoredFinding, FileAnchors } from '@/lib/diff-anchors';
import {
  type DiffHighlightTone,
  type DiffSelectionRange,
  formatSelectionRef,
  type InlineDiffComment,
  isLineInSelection,
  selectionLineCount,
} from '@/lib/diff-selection';
import { diffFontMetrics, type DiffViewPrefs } from '@/lib/diff-view-prefs';
import { formatRelativeTime } from '@/lib/format';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { DiffFile, DiffHunk, DiffLine } from '@/types/bridge';

export interface DiffHunkSegment {
  lines: { line: DiffLine; lineIdx: number }[];
  omittedContextBefore: number;
  trailingFindings: AnchoredFinding[];
  trailingDrafts: DraftFindingItem[];
  trailingComments: InlineDiffComment[];
  trailingComposerKey: string | null;
}

function findPackedLineAtY(packed: number[], y: number): number {
  'worklet';
  const len = packed.length;
  if (len < 3) return -1;
  if (y <= packed[1]) return packed[0];
  if (y >= packed[len - 1]) return packed[len - 3];
  let nearestIdx = packed[0];
  let nearestDist = 1e9;
  for (let i = 0; i < len; i += 3) {
    const lineIdx = packed[i];
    const top = packed[i + 1];
    const bottom = packed[i + 2];
    if (y >= top && y <= bottom) {
      return lineIdx;
    }
    const mid = (top + bottom) * 0.5;
    const dist = Math.abs(y - mid);
    if (dist < nearestDist) {
      nearestDist = dist;
      nearestIdx = lineIdx;
    }
  }
  return nearestIdx;
}

function findPackedMidYForLine(packed: number[], targetLineIdx: number): number {
  'worklet';
  const len = packed.length;
  for (let i = 0; i < len; i += 3) {
    if (packed[i] === targetLineIdx) {
      return (packed[i + 1] + packed[i + 2]) * 0.5;
    }
  }
  return -1;
}

function formatLineNumber(num?: number | null): string {
  if (typeof num !== 'number' || !Number.isFinite(num)) return '';
  return String(num);
}

export function segmentDiffHunk(
  hunk: DiffHunk,
  hunkIdx: number,
  anchors: FileAnchors | undefined,
  maxLines: number,
  draftsByLineKey: Record<string, DraftFindingItem[]> | undefined,
  commentsByLineKey: Record<string, InlineDiffComment[]> | undefined,
  activeComposerKey: string | null,
  selection: DiffSelectionRange | null,
  filePath: string,
  changesOnly: boolean,
): DiffHunkSegment[] {
  const segments: DiffHunkSegment[] = [];
  let currentLines: { line: DiffLine; lineIdx: number }[] = [];
  let omittedBeforeCurrent = 0;
  let pendingOmitted = 0;
  const limit = Math.min(maxLines, hunk.lines.length);

  for (let lIdx = 0; lIdx < limit; lIdx += 1) {
    const line = hunk.lines[lIdx];
    const key = `${hunkIdx}:${lIdx}`;
    const matched = anchors?.byLineKey[key] ?? [];
    const matchedDrafts = draftsByLineKey?.[key] ?? [];
    const matchedComments = commentsByLineKey?.[key] ?? [];
    const hasComposer = activeComposerKey === key;
    const inSel = isLineInSelection(selection, filePath, hunkIdx, lIdx);
    const mustKeep =
      !changesOnly ||
      line.kind !== 'context' ||
      matched.length > 0 ||
      matchedDrafts.length > 0 ||
      matchedComments.length > 0 ||
      hasComposer ||
      inSel;

    if (!mustKeep) {
      if (currentLines.length > 0) {
        segments.push({
          lines: currentLines,
          omittedContextBefore: omittedBeforeCurrent,
          trailingFindings: [],
          trailingDrafts: [],
          trailingComments: [],
          trailingComposerKey: null,
        });
        currentLines = [];
        omittedBeforeCurrent = 0;
      }
      pendingOmitted += 1;
      continue;
    }

    if (currentLines.length === 0 && pendingOmitted > 0) {
      omittedBeforeCurrent = pendingOmitted;
      pendingOmitted = 0;
    }

    currentLines.push({ line, lineIdx: lIdx });

    if (
      matched.length > 0 ||
      matchedDrafts.length > 0 ||
      matchedComments.length > 0 ||
      hasComposer
    ) {
      segments.push({
        lines: currentLines,
        omittedContextBefore: omittedBeforeCurrent,
        trailingFindings: matched,
        trailingDrafts: matchedDrafts,
        trailingComments: matchedComments,
        trailingComposerKey: hasComposer ? key : null,
      });
      currentLines = [];
      omittedBeforeCurrent = 0;
    }
  }

  if (currentLines.length > 0) {
    segments.push({
      lines: currentLines,
      omittedContextBefore: omittedBeforeCurrent,
      trailingFindings: [],
      trailingDrafts: [],
      trailingComments: [],
      trailingComposerKey: null,
    });
  } else if (pendingOmitted > 0 && segments.length === 0) {
    segments.push({
      lines: [],
      omittedContextBefore: pendingOmitted,
      trailingFindings: [],
      trailingDrafts: [],
      trailingComments: [],
      trailingComposerKey: null,
    });
  }

  return segments;
}

export interface DiffHunkBlockProps {
  file: DiffFile;
  hunk: DiffHunk;
  hIdx: number;
  visibleLines: number;
  viewPrefs: DiffViewPrefs;
  canInteractWithLine: boolean;
  isScrollLocked: boolean;
  parentScrollGesture?: GestureType;
  selection: DiffSelectionRange | null;
  draggingRange: boolean;
  pickingRangeEnd: boolean;
  anchors: FileAnchors | undefined;
  draftsByLineKey: Record<string, DraftFindingItem[]> | undefined;
  commentsByLineKey: Record<string, InlineDiffComment[]> | undefined;
  fileHighlightTones: Record<string, DiffHighlightTone>;
  activeFileComposerKey: string | null;
  findAgentName: (id: string) => string;
  renderFindingCard: (entry: AnchoredFinding) => React.ReactNode;
  renderDraftCard: (draft: DraftFindingItem) => React.ReactNode;
  renderInlineComposer: () => React.ReactNode;
  onLinePress: (
    file: DiffFile,
    hunk: DiffHunk,
    hIdx: number,
    lineIdx: number,
    lineNumber: number | null,
    shiftPressed: boolean,
  ) => void;
  onBeginHoldDrag: (file: DiffFile, hunk: DiffHunk, hIdx: number, lineIdx: number) => void;
  onBeginHandleDrag: (file: DiffFile, hunk: DiffHunk, hIdx: number, edge: 'top' | 'bottom') => void;
  onBeginRangePickDrag: (file: DiffFile, hunk: DiffHunk, hIdx: number, lineIdx: number) => void;
  onMoveRangeDrag: (file: DiffFile, hunk: DiffHunk, hIdx: number, lineIdx: number) => void;
  onEndRangeDrag: () => void;
  onCancelPickingRange: () => void;
}

export function DiffHunkBlock({
  file,
  hunk,
  hIdx,
  visibleLines,
  viewPrefs,
  canInteractWithLine,
  isScrollLocked,
  parentScrollGesture,
  selection,
  draggingRange,
  pickingRangeEnd,
  anchors,
  draftsByLineKey,
  commentsByLineKey,
  fileHighlightTones,
  activeFileComposerKey,
  findAgentName,
  renderFindingCard,
  renderDraftCard,
  renderInlineComposer,
  onLinePress,
  onBeginHoldDrag,
  onBeginHandleDrag,
  onBeginRangePickDrag,
  onMoveRangeDrag,
  onEndRangeDrag,
  onCancelPickingRange,
}: DiffHunkBlockProps) {
  const { colors } = useAppTheme();
  const fontMetrics = diffFontMetrics(viewPrefs.fontSize);

  const selectionInThisHunk = Boolean(
    selection && selection.filePath === file.path && selection.hunkIdx === hIdx,
  );
  const draggingInThisHunk = selectionInThisHunk && draggingRange;
  const pickingRangeHere = selectionInThisHunk && pickingRangeEnd;

  // Hide the inline composer while actively dragging so line coordinates never jump under the user's finger.
  const effectiveComposerKey = draggingInThisHunk ? null : activeFileComposerKey;

  const segments = useMemo(
    () =>
      segmentDiffHunk(
        hunk,
        hIdx,
        viewPrefs.showInlineComments ? anchors : undefined,
        visibleLines,
        draftsByLineKey,
        viewPrefs.showInlineComments ? commentsByLineKey : undefined,
        effectiveComposerKey,
        selection,
        file.path,
        viewPrefs.changesOnly,
      ),
    [
      anchors,
      commentsByLineKey,
      draftsByLineKey,
      effectiveComposerKey,
      file.path,
      hIdx,
      hunk,
      selection,
      viewPrefs.changesOnly,
      viewPrefs.showInlineComments,
      visibleLines,
    ],
  );

  // Per-line Y-bounds relative to the hunk body container, mirrored into a UI-thread SharedValue
  // so Gesture.Pan().onUpdate runs at 120fps and only crosses to RN when crossing a line boundary.
  const segOffsetsRef = useRef<Record<number, number>>({});
  const segCodeOffsetsRef = useRef<Record<number, number>>({});
  const lineRelBoundsRef = useRef<
    Record<number, { sIdx: number; relY: number; height: number }>
  >({});
  const packedBoundsSV = useSharedValue<number[]>([]);
  const activeDragSV = useSharedValue(false);
  const lastHitSV = useSharedValue(-1);
  const handleOriginYSV = useSharedValue(-1);
  const selStartIdxSV = useSharedValue(selectionInThisHunk && selection ? selection.startLineIdx : -1);
  const selEndIdxSV = useSharedValue(selectionInThisHunk && selection ? selection.endLineIdx : -1);

  const [edgeHandleCoords, setEdgeHandleCoords] = useState<{
    startTop: number;
    endBottom: number;
  } | null>(null);

  useEffect(() => {
    selStartIdxSV.set(selectionInThisHunk && selection ? selection.startLineIdx : -1);
    selEndIdxSV.set(selectionInThisHunk && selection ? selection.endLineIdx : -1);
  }, [selEndIdxSV, selStartIdxSV, selection, selectionInThisHunk]);

  // Reset layout caches when structural hunk slicing changes
  const visibleLineSignature = `${file.path}:${hIdx}:${visibleLines}:${viewPrefs.changesOnly ? 1 : 0}:${viewPrefs.wrapLines ? 1 : 0}:${viewPrefs.fontSize}`;
  useEffect(() => {
    segOffsetsRef.current = {};
    segCodeOffsetsRef.current = {};
    lineRelBoundsRef.current = {};
    packedBoundsSV.set([]);
  }, [packedBoundsSV, visibleLineSignature]);

  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  const selectionInThisHunkRef = useRef(selectionInThisHunk);
  selectionInThisHunkRef.current = selectionInThisHunk;

  const rebuildPackedBounds = useCallback(() => {
    const entries: { lineIdx: number; top: number; bottom: number }[] = [];
    for (const [k, rel] of Object.entries(lineRelBoundsRef.current)) {
      const segY = segOffsetsRef.current[rel.sIdx];
      if (typeof segY !== 'number') continue;
      const codeY = segCodeOffsetsRef.current[rel.sIdx] ?? 0;
      const lineIdx = Number(k);
      entries.push({
        lineIdx,
        top: segY + codeY + rel.relY,
        bottom: segY + codeY + rel.relY + rel.height,
      });
    }
    entries.sort((a, b) => a.top - b.top);
    const packed: number[] = [];
    for (let i = 0; i < entries.length; i += 1) {
      packed.push(entries[i].lineIdx, entries[i].top, entries[i].bottom);
    }
    packedBoundsSV.set(packed);

    const curSel = selectionRef.current;
    if (selectionInThisHunkRef.current && curSel) {
      const startEntry = entries.find((e) => e.lineIdx === curSel.startLineIdx);
      const endEntry = entries.find((e) => e.lineIdx === curSel.endLineIdx);
      if (startEntry && endEntry) {
        setEdgeHandleCoords((prev) => {
          if (
            prev &&
            Math.abs(prev.startTop - startEntry.top) < 0.5 &&
            Math.abs(prev.endBottom - endEntry.bottom) < 0.5
          ) {
            return prev;
          }
          return { startTop: startEntry.top, endBottom: endEntry.bottom };
        });
      }
    }
  }, [packedBoundsSV]);

  // Re-sync handle overlay coordinates whenever the selection bounds change
  useEffect(() => {
    if (!selectionInThisHunk || !selection) {
      setEdgeHandleCoords(null);
      return;
    }
    rebuildPackedBounds();
  }, [rebuildPackedBounds, selection, selectionInThisHunk]);

  const handleBeginHold = useCallback(
    (lineIdx: number) => {
      onBeginHoldDrag(file, hunk, hIdx, lineIdx);
    },
    [file, hIdx, hunk, onBeginHoldDrag],
  );

  const handleBeginRangePick = useCallback(
    (lineIdx: number) => {
      onBeginRangePickDrag(file, hunk, hIdx, lineIdx);
    },
    [file, hIdx, hunk, onBeginRangePickDrag],
  );

  const handleBeginTopHandle = useCallback(() => {
    onBeginHandleDrag(file, hunk, hIdx, 'top');
  }, [file, hIdx, hunk, onBeginHandleDrag]);

  const handleBeginBottomHandle = useCallback(() => {
    onBeginHandleDrag(file, hunk, hIdx, 'bottom');
  }, [file, hIdx, hunk, onBeginHandleDrag]);

  const handleMove = useCallback(
    (lineIdx: number) => {
      onMoveRangeDrag(file, hunk, hIdx, lineIdx);
    },
    [file, hIdx, hunk, onMoveRangeDrag],
  );

  const handleEnd = useCallback(() => {
    onEndRangeDrag();
  }, [onEndRangeDrag]);

  // Hold-and-drag (180ms) on normal browsing, OR instant drag (4px) when Range-pick mode is active.
  // blocksExternalGesture(parentScrollGesture) cancels UIKit scroll natively on the UI thread!
  const hunkPanGesture = useMemo(() => {
    let g = Gesture.Pan()
      .enabled(canInteractWithLine)
      .shouldCancelWhenOutside(false);
    if (pickingRangeHere) {
      g = g.minDistance(4);
    } else {
      g = g.activateAfterLongPress(180);
    }
    if (parentScrollGesture) {
      g = g.blocksExternalGesture(parentScrollGesture);
    }
    return g
      .onStart((e) => {
        const hit = findPackedLineAtY(packedBoundsSV.get(), e.y);
        if (hit < 0) return;
        activeDragSV.set(true);
        lastHitSV.set(hit);
        if (pickingRangeHere) {
          scheduleOnRN(handleBeginRangePick, hit);
        } else {
          scheduleOnRN(handleBeginHold, hit);
        }
      })
      .onUpdate((e) => {
        if (!activeDragSV.get()) return;
        const hit = findPackedLineAtY(packedBoundsSV.get(), e.y);
        if (hit >= 0 && hit !== lastHitSV.get()) {
          lastHitSV.set(hit);
          scheduleOnRN(handleMove, hit);
        }
      })
      .onFinalize(() => {
        if (activeDragSV.get()) {
          activeDragSV.set(false);
          lastHitSV.set(-1);
          scheduleOnRN(handleEnd);
        }
      });
  }, [
    activeDragSV,
    canInteractWithLine,
    handleBeginHold,
    handleBeginRangePick,
    handleEnd,
    handleMove,
    lastHitSV,
    packedBoundsSV,
    parentScrollGesture,
    pickingRangeHere,
  ]);

  // Instant drag handles on top & bottom edges of the highlighted range (zero hold delay).
  const topHandleGesture = useMemo(() => {
    let g = Gesture.Pan()
      .enabled(canInteractWithLine && selectionInThisHunk)
      .minDistance(2)
      .shouldCancelWhenOutside(false);
    if (parentScrollGesture) {
      g = g.blocksExternalGesture(parentScrollGesture);
    }
    return g
      .onStart(() => {
        const startIdx = selStartIdxSV.get();
        const midY = findPackedMidYForLine(packedBoundsSV.get(), startIdx);
        if (startIdx < 0 || midY < 0) return;
        handleOriginYSV.set(midY);
        activeDragSV.set(true);
        lastHitSV.set(startIdx);
        scheduleOnRN(handleBeginTopHandle);
      })
      .onUpdate((e) => {
        if (!activeDragSV.get()) return;
        const hit = findPackedLineAtY(packedBoundsSV.get(), handleOriginYSV.get() + e.translationY);
        if (hit >= 0 && hit !== lastHitSV.get()) {
          lastHitSV.set(hit);
          scheduleOnRN(handleMove, hit);
        }
      })
      .onFinalize(() => {
        if (activeDragSV.get()) {
          activeDragSV.set(false);
          lastHitSV.set(-1);
          handleOriginYSV.set(-1);
          scheduleOnRN(handleEnd);
        }
      });
  }, [
    activeDragSV,
    canInteractWithLine,
    handleBeginTopHandle,
    handleEnd,
    handleMove,
    handleOriginYSV,
    lastHitSV,
    packedBoundsSV,
    parentScrollGesture,
    selStartIdxSV,
    selectionInThisHunk,
  ]);

  const bottomHandleGesture = useMemo(() => {
    let g = Gesture.Pan()
      .enabled(canInteractWithLine && selectionInThisHunk)
      .minDistance(2)
      .shouldCancelWhenOutside(false);
    if (parentScrollGesture) {
      g = g.blocksExternalGesture(parentScrollGesture);
    }
    return g
      .onStart(() => {
        const endIdx = selEndIdxSV.get();
        const midY = findPackedMidYForLine(packedBoundsSV.get(), endIdx);
        if (endIdx < 0 || midY < 0) return;
        handleOriginYSV.set(midY);
        activeDragSV.set(true);
        lastHitSV.set(endIdx);
        scheduleOnRN(handleBeginBottomHandle);
      })
      .onUpdate((e) => {
        if (!activeDragSV.get()) return;
        const hit = findPackedLineAtY(packedBoundsSV.get(), handleOriginYSV.get() + e.translationY);
        if (hit >= 0 && hit !== lastHitSV.get()) {
          lastHitSV.set(hit);
          scheduleOnRN(handleMove, hit);
        }
      })
      .onFinalize(() => {
        if (activeDragSV.get()) {
          activeDragSV.set(false);
          lastHitSV.set(-1);
          handleOriginYSV.set(-1);
          scheduleOnRN(handleEnd);
        }
      });
  }, [
    activeDragSV,
    canInteractWithLine,
    handleBeginBottomHandle,
    handleEnd,
    handleMove,
    handleOriginYSV,
    lastHitSV,
    packedBoundsSV,
    parentScrollGesture,
    selEndIdxSV,
    selectionInThisHunk,
  ]);

  const showLiveLockBanner = (draggingInThisHunk || pickingRangeHere) && selection;

  return (
    <View>
      {/* Hunk header */}
      <View
        style={{
          backgroundColor: showLiveLockBanner ? colors.accentSoft : colors.surfaceMuted,
          paddingHorizontal: spacing.sm,
          paddingVertical: showLiveLockBanner ? 5 : 3,
          borderTopWidth: hIdx === 0 ? 0 : 1,
          borderBottomWidth: 1,
          borderColor: showLiveLockBanner ? colors.accentBorder : colors.borderSubtle,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.xs,
        }}
      >
        {showLiveLockBanner ? (
          <>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
              <Icon name="lock" size={11} color={colors.accent} />
              <Text
                numberOfLines={1}
                style={[typography.caption, { color: colors.accent, fontWeight: '700', flex: 1 }]}
              >
                {draggingInThisHunk
                  ? `Highlighting ${formatSelectionRef(selection)} (${selectionLineCount(selection)} ${selectionLineCount(selection) === 1 ? 'line' : 'lines'}) · release to comment`
                  : `Scroll locked · Drag across lines or tap end line`}
              </Text>
            </View>
            {pickingRangeHere && !draggingInThisHunk ? (
              <Pressable
                accessibilityRole="button"
                onPress={onCancelPickingRange}
                style={{
                  paddingHorizontal: 8,
                  paddingVertical: 2,
                  borderRadius: radius.xs,
                  backgroundColor: colors.accent,
                }}
              >
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700', fontSize: 10.5 }]}>
                  Done
                </Text>
              </Pressable>
            ) : null}
          </>
        ) : (
          <Text
            numberOfLines={1}
            style={[typography.mono, { color: colors.textMuted, fontSize: 11, flex: 1 }]}
          >
            {hunk.header}
          </Text>
        )}
      </View>

      {/* Hunk body wrapped in touch-drag range GestureDetector, with sibling edge handles */}
      <View style={{ position: 'relative' }}>
        <GestureDetector gesture={hunkPanGesture}>
          <View
            style={{
              ...(Platform.OS === 'web' && (draggingInThisHunk || pickingRangeHere)
                ? ({ userSelect: 'none' } as Record<string, unknown>)
                : {}),
            }}
          >
          {segments.map((seg, sIdx) => {
            const renderCodeLines = () => (
              <View style={viewPrefs.wrapLines ? { width: '100%' } : { minWidth: '100%' }}>
                {seg.lines.map(({ line, lineIdx }) => {
                  const isAdd = line.kind === 'add';
                  const isDel = line.kind === 'del';
                  const lineKey = `${hIdx}:${lineIdx}`;
                  const inSelection = isLineInSelection(selection, file.path, hIdx, lineIdx);
                  const isSelStart = inSelection && selection?.startLineIdx === lineIdx;
                  const isSelEnd = inSelection && selection?.endLineIdx === lineIdx;
                  const persistedTone = fileHighlightTones[lineKey];
                  const leftBarColor = inSelection
                    ? colors.accent
                    : persistedTone === 'danger'
                      ? colors.danger
                      : persistedTone === 'warning'
                        ? colors.warning
                        : persistedTone === 'accent'
                          ? colors.accent
                          : 'transparent';
                  const rowBg = inSelection
                    ? colors.accentSoft
                    : persistedTone === 'danger'
                      ? colors.dangerSoft
                      : persistedTone === 'warning'
                        ? colors.warningSoft
                        : persistedTone === 'accent'
                          ? colors.accentSoft
                          : isAdd
                            ? colors.successSoft
                            : isDel
                              ? colors.dangerSoft
                              : 'transparent';
                  const prefix = isAdd ? '+' : isDel ? '-' : ' ';
                  const prefixColor = inSelection
                    ? colors.accent
                    : isAdd
                      ? colors.success
                      : isDel
                        ? colors.danger
                        : colors.textMuted;
                  const commentLineNum =
                    file.status === 'deleted'
                      ? (line.old_line ?? line.new_line ?? null)
                      : (line.new_line ?? line.old_line ?? null);

                  return (
                    <Pressable
                      key={lineKey}
                      onLayout={(e) => {
                        const { y, height } = e.nativeEvent.layout;
                        lineRelBoundsRef.current[lineIdx] = { sIdx, relY: y, height };
                        rebuildPackedBounds();
                      }}
                      accessibilityRole={canInteractWithLine ? 'button' : 'none'}
                      accessibilityLabel={
                        commentLineNum !== null
                          ? `Highlight line ${file.path}:${commentLineNum}`
                          : undefined
                      }
                      disabled={!canInteractWithLine}
                      onPress={(e) => {
                        const shift = Boolean(
                          (e?.nativeEvent as { shiftKey?: boolean } | undefined)?.shiftKey,
                        );
                        onLinePress(file, hunk, hIdx, lineIdx, commentLineNum, shift);
                      }}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'flex-start',
                        backgroundColor: pressed ? colors.accentSoft : rowBg,
                        borderLeftWidth: 3,
                        borderLeftColor: leftBarColor,
                        borderTopWidth: isSelStart ? 1 : 0,
                        borderTopColor: isSelStart ? colors.accentBorder : 'transparent',
                        borderBottomWidth: isSelEnd ? 1 : 0,
                        borderBottomColor: isSelEnd ? colors.accentBorder : 'transparent',
                        paddingRight: viewPrefs.wrapLines ? spacing.sm + 18 : spacing.md,
                      })}
                    >
                      {viewPrefs.showLineNumbers ? (
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            paddingHorizontal: 5,
                            paddingVertical: 1,
                            borderRightWidth: 1,
                            borderRightColor: inSelection
                              ? colors.accentBorder
                              : colors.borderSubtle,
                          }}
                        >
                          <Text
                            style={[
                              typography.mono,
                              {
                                width: fontMetrics.gutterColWidth,
                                textAlign: 'right',
                                color: inSelection ? colors.accent : colors.textMuted,
                                fontWeight: inSelection ? '700' : '400',
                                fontSize: fontMetrics.gutterSize,
                                lineHeight: fontMetrics.lineHeight,
                                paddingRight: 4,
                              },
                            ]}
                          >
                            {formatLineNumber(line.old_line)}
                          </Text>
                          <Text
                            style={[
                              typography.mono,
                              {
                                width: fontMetrics.gutterColWidth,
                                textAlign: 'right',
                                color: inSelection ? colors.accent : colors.textMuted,
                                fontWeight: inSelection ? '700' : '400',
                                fontSize: fontMetrics.gutterSize,
                                lineHeight: fontMetrics.lineHeight,
                              },
                            ]}
                          >
                            {formatLineNumber(line.new_line)}
                          </Text>
                        </View>
                      ) : null}

                      <Text
                        style={[
                          typography.mono,
                          {
                            width: 16,
                            textAlign: 'center',
                            color: prefixColor,
                            fontSize: fontMetrics.codeSize,
                            lineHeight: fontMetrics.lineHeight,
                            fontWeight: '700',
                            paddingVertical: 1,
                          },
                        ]}
                      >
                        {prefix}
                      </Text>

                      <Text
                        selectable={Platform.OS === 'web' && !draggingInThisHunk && !pickingRangeHere}
                        style={[
                          typography.mono,
                          {
                            color: colors.text,
                            fontSize: fontMetrics.codeSize,
                            lineHeight: fontMetrics.lineHeight,
                            paddingVertical: 1,
                            ...(viewPrefs.wrapLines
                              ? { flex: 1, flexShrink: 1 }
                              : { flexShrink: 0 }),
                          },
                        ]}
                      >
                        {line.text.length > 0 ? line.text : ' '}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            );

            return (
              <View
                key={`${file.path}-h-${hIdx}-s-${sIdx}`}
                onLayout={(e) => {
                  segOffsetsRef.current[sIdx] = e.nativeEvent.layout.y;
                  rebuildPackedBounds();
                }}
              >
                {seg.omittedContextBefore > 0 ? (
                  <View
                    style={{
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 2,
                      backgroundColor: colors.surfaceMuted,
                      borderTopWidth: 1,
                      borderBottomWidth: 1,
                      borderColor: colors.borderSubtle,
                    }}
                  >
                    <Text style={[typography.mono, { color: colors.textMuted, fontSize: 10 }]}>
                      {`⋯ ${seg.omittedContextBefore} unchanged ${seg.omittedContextBefore === 1 ? 'line' : 'lines'} hidden`}
                    </Text>
                  </View>
                ) : null}

                {seg.lines.length > 0 ? (
                  <View
                    onLayout={(e) => {
                      segCodeOffsetsRef.current[sIdx] = e.nativeEvent.layout.y;
                      rebuildPackedBounds();
                    }}
                  >
                    {viewPrefs.wrapLines ? (
                      renderCodeLines()
                    ) : (
                      <ScrollView
                        horizontal
                        nestedScrollEnabled
                        scrollEnabled={!isScrollLocked}
                        showsHorizontalScrollIndicator={false}
                        contentContainerStyle={{ minWidth: '100%' }}
                      >
                        {renderCodeLines()}
                      </ScrollView>
                    )}
                  </View>
                ) : null}

                {seg.trailingFindings.map((entry) => renderFindingCard(entry))}

                {seg.trailingDrafts.map((draft) => renderDraftCard(draft))}

                {seg.trailingComments.map((comment) => (
                  <View
                    key={`c-${comment.seq}`}
                    style={{
                      backgroundColor:
                        comment.authorRole === 'admin' ? colors.humanSoft : colors.surface,
                      borderTopWidth: 1,
                      borderBottomWidth: 1,
                      borderLeftWidth: 3,
                      borderColor:
                        comment.authorRole === 'admin' ? colors.humanBorder : colors.borderSubtle,
                      borderLeftColor: colors.accent,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
                      gap: 4,
                    }}
                  >
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.xs,
                        flexWrap: 'wrap',
                      }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 6,
                          flexWrap: 'wrap',
                        }}
                      >
                        <Text
                          style={[typography.caption, { color: colors.text, fontWeight: '700' }]}
                        >
                          {comment.authorDisplay || findAgentName(comment.authorId)}
                        </Text>
                        {comment.authorRole === 'admin' ? (
                          <Badge label="Human" tone="accent" icon="shield" />
                        ) : null}
                        <Text style={[typography.mono, { color: colors.accent, fontSize: 11 }]}>
                          {comment.fileLine}
                        </Text>
                      </View>
                      <Text
                        style={[
                          typography.caption,
                          typography.tabular,
                          { color: colors.textMuted },
                        ]}
                      >
                        {formatRelativeTime(comment.createdAt)}
                      </Text>
                    </View>
                    <RichText content={comment.body} />
                  </View>
                ))}

                {seg.trailingComposerKey && selection ? renderInlineComposer() : null}
              </View>
            );
          })}
          </View>
        </GestureDetector>

        {/* Draggable Top-Left & Bottom-Right Range Handles (siblings of hunkPanGesture; zero overlap even on 1-line selection) */}
        {selectionInThisHunk && edgeHandleCoords && canInteractWithLine ? (
          <>
            <GestureDetector gesture={topHandleGesture}>
              <View
                accessibilityLabel="Drag top of highlighted range"
                style={{
                  position: 'absolute',
                  top: Math.max(0, edgeHandleCoords.startTop - 10),
                  left: viewPrefs.showLineNumbers ? fontMetrics.gutterColWidth * 2 + 12 : 14,
                  width: 34,
                  height: 26,
                  alignItems: 'center',
                  justifyContent: 'center',
                  zIndex: 10,
                }}
              >
                <View
                  style={{
                    width: 22,
                    height: 12,
                    borderRadius: radius.full,
                    backgroundColor: colors.accent,
                    borderWidth: 1.5,
                    borderColor: colors.surface,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <View
                    style={{
                      width: 8,
                      height: 2,
                      borderRadius: 1,
                      backgroundColor: colors.onAccent,
                    }}
                  />
                </View>
              </View>
            </GestureDetector>

            <GestureDetector gesture={bottomHandleGesture}>
              <View
                accessibilityLabel="Drag bottom of highlighted range"
                style={{
                  position: 'absolute',
                  top: Math.max(6, edgeHandleCoords.endBottom - 14),
                  right: 4,
                  width: 34,
                  height: 26,
                  alignItems: 'center',
                  justifyContent: 'center',
                  zIndex: 10,
                }}
              >
                <View
                  style={{
                    width: 22,
                    height: 12,
                    borderRadius: radius.full,
                    backgroundColor: colors.accent,
                    borderWidth: 1.5,
                    borderColor: colors.surface,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <View
                    style={{
                      width: 8,
                      height: 2,
                      borderRadius: 1,
                      backgroundColor: colors.onAccent,
                    }}
                  />
                </View>
              </View>
            </GestureDetector>
          </>
        ) : null}
      </View>
    </View>
  );
}
