import * as Haptics from 'expo-haptics';
import * as Linking from 'expo-linking';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Platform,
  Pressable,
  ScrollView,
  Text,
  TextInput,
  View,
} from 'react-native';

import { Badge, type BadgeTone } from '@/components/badge';
import { Icon } from '@/components/icon';
import type { DiffStaleInfo, DraftFindingItem } from '@/components/pr-review-composer';
import { RichText } from '@/components/rich-text';
import { ApiError } from '@/lib/api';
import {
  type AnchoredFinding,
  type FileAnchors,
  formatDraftSummaryWithRemovedLine,
  indexDraftFindingsForFile as indexAnchoredDraftFindingsForFile,
  indexReviewFindingsOnDiff,
  normalizeDiffPath,
  parseFileLineReferences,
  resolveDiffLineDraftTarget,
} from '@/lib/diff-anchors';
import {
  createSingleLineSelection,
  type DiffHighlightTone,
  type DiffSelectionRange,
  extendSelectionInHunk,
  extractSelectionSnippet,
  formatSelectionRef,
  type InlineDiffComment,
  indexInlineCommentsForFile,
  isLineInSelection,
  matchLineRangeKeysInFile,
  mergeHighlightTone,
  selectionLineCount,
  severityToHighlightTone,
  stepSelectionEnd,
} from '@/lib/diff-selection';
import { formatRelativeTime, formatVerdictLabel, sanitizeHttpUrl, shortSha } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  DiffFile,
  DiffFileStatus,
  DiffHunk,
  DiffLine,
  FindingSeverity,
  ItemDiffResponse,
  Message,
  ReviewRecord,
  WorkItem,
} from '@/types/bridge';

export interface PrDiffViewerProps {
  item: WorkItem;
  reviews: ReviewRecord[];
  messages?: Message[];
  onCommentOnLine?: (
    filePath: string,
    startLine: number | null,
    endLine?: number | null,
  ) => void;
  onPostInlineComment?: (payload: { fileLine: string; body: string }) => Promise<void>;
  canReview?: boolean;
  draftFindings?: DraftFindingItem[];
  onAddDraftFinding?: (finding: Omit<DraftFindingItem, 'id'>) => void;
  onRemoveDraftFinding?: (id: string) => void;
  onDiffStateChange?: (info: DiffStaleInfo | null) => void;
  refreshNonce?: number;
  onDiffSummary?: (summary: { filesCount: number; additions: number; deletions: number } | null) => void;
}

function severityTone(sev: FindingSeverity): BadgeTone {
  if (sev === 'critical' || sev === 'high') return 'danger';
  if (sev === 'medium') return 'warning';
  return 'muted';
}

function statusMeta(status: DiffFileStatus, binary: boolean): {
  short: string;
  label: string;
  tone: BadgeTone;
} {
  if (binary && status === 'binary') {
    return { short: 'B', label: 'Binary', tone: 'muted' };
  }
  switch (status) {
    case 'added':
      return { short: 'A', label: 'Added', tone: 'success' };
    case 'deleted':
      return { short: 'D', label: 'Deleted', tone: 'danger' };
    case 'renamed':
      return { short: 'R', label: 'Renamed', tone: 'accent' };
    case 'binary':
      return { short: 'B', label: 'Binary', tone: 'muted' };
    case 'modified':
    default:
      return { short: 'M', label: 'Modified', tone: 'neutral' };
  }
}

function fileBasename(path: string): string {
  const parts = path.split('/');
  return parts[parts.length - 1] || path;
}

function formatLineNumber(num?: number | null): string {
  if (typeof num !== 'number' || !Number.isFinite(num)) return '';
  return String(num);
}

const INITIAL_FILE_LINE_CAP = 200;
const SHOW_MORE_LINE_STEP = 200;

type InlineComposerMode = 'comment' | 'finding';

const DRAFT_SEVERITIES: { value: FindingSeverity; label: string; tone: BadgeTone }[] = [
  { value: 'low', label: 'Low', tone: 'muted' },
  { value: 'medium', label: 'Medium', tone: 'warning' },
  { value: 'high', label: 'High', tone: 'danger' },
  { value: 'critical', label: 'Critical', tone: 'danger' },
];

interface HunkSegment {
  lines: { line: DiffLine; lineIdx: number }[];
  trailingFindings: AnchoredFinding[];
  trailingDrafts: DraftFindingItem[];
  trailingComments: InlineDiffComment[];
  trailingComposerKey: string | null;
}

interface IndexedDraftsForFile {
  byLineKey: Record<string, DraftFindingItem[]>;
  highlightedTones: Record<string, DiffHighlightTone>;
}

function indexDraftFindingsWithHighlights(
  file: DiffFile,
  draftFindings: ReadonlyArray<DraftFindingItem>,
): IndexedDraftsForFile {
  const byLineKey = indexAnchoredDraftFindingsForFile(file, draftFindings);
  const highlightedTones: Record<string, DiffHighlightTone> = {};
  if (draftFindings.length === 0) return { byLineKey, highlightedTones };
  const normFile = normalizeDiffPath(file.path);

  for (const [key, list] of Object.entries(byLineKey)) {
    for (const draft of list) {
      highlightedTones[key] = mergeHighlightTone(
        highlightedTones[key],
        severityToHighlightTone(draft.severity),
      );
    }
  }
  for (const draft of draftFindings) {
    const tone = severityToHighlightTone(draft.severity);
    for (const ref of parseFileLineReferences(draft.file_line)) {
      if (ref.startLine === null) continue;
      if (ref.path !== normFile && !normFile.endsWith(`/${ref.path}`)) continue;
      const matched = matchLineRangeKeysInFile(file, ref.startLine, ref.endLine);
      for (const key of matched.keys) {
        highlightedTones[key] = mergeHighlightTone(highlightedTones[key], tone);
      }
    }
  }
  return { byLineKey, highlightedTones };
}

function buildFileHighlightTones(
  file: DiffFile,
  anchors: FileAnchors | undefined,
  draftHighlights: Record<string, DiffHighlightTone> | undefined,
  inlineCommentHighlights: Record<string, true> | undefined,
): Record<string, DiffHighlightTone> {
  const tones: Record<string, DiffHighlightTone> = {};
  if (anchors) {
    for (const [lineKey, list] of Object.entries(anchors.byLineKey)) {
      for (const entry of list) {
        const tone = severityToHighlightTone(entry.finding.severity);
        tones[lineKey] = mergeHighlightTone(tones[lineKey], tone);
        for (const ref of parseFileLineReferences(entry.finding.file_line)) {
          if (ref.startLine === null) continue;
          const matched = matchLineRangeKeysInFile(file, ref.startLine, ref.endLine);
          for (const k of matched.keys) {
            tones[k] = mergeHighlightTone(tones[k], tone);
          }
        }
      }
    }
  }
  if (draftHighlights) {
    for (const [k, tone] of Object.entries(draftHighlights)) {
      tones[k] = mergeHighlightTone(tones[k], tone);
    }
  }
  if (inlineCommentHighlights) {
    for (const k of Object.keys(inlineCommentHighlights)) {
      tones[k] = mergeHighlightTone(tones[k], 'accent');
    }
  }
  return tones;
}
interface VisibleFileSlice {
  hunks: { hunk: DiffHunk; hIdx: number; visibleLines: number }[];
  renderedLines: number;
  totalLines: number;
  hiddenLines: number;
  hiddenFindings: number;
}

function sliceFileHunksByLineLimit(
  file: DiffFile,
  anchors: FileAnchors | undefined,
  lineLimit: number,
): VisibleFileSlice {
  const totalLines = file.hunks.reduce((sum, h) => sum + h.lines.length, 0);
  const hunks: { hunk: DiffHunk; hIdx: number; visibleLines: number }[] = [];
  let remaining = lineLimit;
  let renderedLines = 0;
  let hiddenFindings = 0;

  for (let hIdx = 0; hIdx < file.hunks.length; hIdx += 1) {
    const hunk = file.hunks[hIdx];
    const take = Math.min(hunk.lines.length, remaining);
    if (take > 0) {
      hunks.push({ hunk, hIdx, visibleLines: take });
      renderedLines += take;
      remaining -= take;
    }
    if (take < hunk.lines.length && anchors) {
      for (let lIdx = take; lIdx < hunk.lines.length; lIdx += 1) {
        const list = anchors.byLineKey[`${hIdx}:${lIdx}`];
        if (list) hiddenFindings += list.length;
      }
    }
  }

  return {
    hunks,
    renderedLines,
    totalLines,
    hiddenLines: Math.max(0, totalLines - renderedLines),
    hiddenFindings,
  };
}

function segmentHunkByFindings(
  hunk: DiffHunk,
  hunkIdx: number,
  anchors: FileAnchors | undefined,
  maxLines = hunk.lines.length,
  draftsByLineKey?: Record<string, DraftFindingItem[]>,
  commentsByLineKey?: Record<string, InlineDiffComment[]>,
  activeComposerKey?: string | null,
): HunkSegment[] {
  const segments: HunkSegment[] = [];
  let currentLines: { line: DiffLine; lineIdx: number }[] = [];
  const limit = Math.min(maxLines, hunk.lines.length);

  for (let lIdx = 0; lIdx < limit; lIdx += 1) {
    const line = hunk.lines[lIdx];
    currentLines.push({ line, lineIdx: lIdx });

    const key = `${hunkIdx}:${lIdx}`;
    const matched = anchors?.byLineKey[key] ?? [];
    const matchedDrafts = draftsByLineKey?.[key] ?? [];
    const matchedComments = commentsByLineKey?.[key] ?? [];
    const hasComposer = activeComposerKey === key;

    if (
      matched.length > 0 ||
      matchedDrafts.length > 0 ||
      matchedComments.length > 0 ||
      hasComposer
    ) {
      segments.push({
        lines: currentLines,
        trailingFindings: matched,
        trailingDrafts: matchedDrafts,
        trailingComments: matchedComments,
        trailingComposerKey: hasComposer ? key : null,
      });
      currentLines = [];
    }
  }

  if (currentLines.length > 0) {
    segments.push({
      lines: currentLines,
      trailingFindings: [],
      trailingDrafts: [],
      trailingComments: [],
      trailingComposerKey: null,
    });
  }
  return segments;
}

function AnchoredFindingCard({
  entry,
  reviewerName,
}: {
  entry: AnchoredFinding;
  reviewerName: string;
}) {
  const { colors } = useAppTheme();
  const sev = entry.finding.severity;
  const accentColor =
    sev === 'critical' || sev === 'high'
      ? colors.danger
      : sev === 'medium'
        ? colors.warning
        : colors.accent;
  const bgColor =
    sev === 'critical' || sev === 'high'
      ? colors.dangerSoft
      : sev === 'medium'
        ? colors.warningSoft
        : colors.surfaceRaised;
  const borderColor =
    sev === 'critical' || sev === 'high'
      ? colors.dangerBorder
      : sev === 'medium'
        ? colors.warningBorder
        : colors.border;

  return (
    <View
      style={{
        backgroundColor: bgColor,
        borderTopWidth: 1,
        borderBottomWidth: 1,
        borderLeftWidth: 3,
        borderColor,
        borderLeftColor: accentColor,
        paddingHorizontal: spacing.md,
        paddingVertical: spacing.sm,
        gap: 5,
        opacity: entry.isOldHead ? 0.78 : 1,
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
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
          <Badge label={sev.toUpperCase()} tone={severityTone(sev)} />
          <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            {reviewerName}
          </Text>
          <Badge
            label={formatVerdictLabel(entry.verdict)}
            tone={
              entry.verdict === 'changes_requested'
                ? 'danger'
                : entry.verdict === 'approved'
                  ? 'success'
                  : 'neutral'
            }
          />
          {entry.isOldHead ? (
            <Badge
              label={`Old head ${shortSha(entry.reviewHeadSha, 7)}`}
              tone="muted"
              icon="alert"
            />
          ) : null}
        </View>
        <Text
          selectable
          style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}
        >
          {entry.finding.file_line}
        </Text>
      </View>

      <Text selectable style={[typography.subhead, { color: colors.text }]}>
        {entry.finding.summary}
      </Text>

      {entry.finding.fix ? (
        <View
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.xs,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            paddingHorizontal: spacing.sm,
            paddingVertical: 5,
          }}
        >
          <Text selectable style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
            {`Suggested fix: ${entry.finding.fix}`}
          </Text>
        </View>
      ) : null}
    </View>
  );
}

export function PrDiffViewer({
  item,
  reviews,
  messages = [],
  onCommentOnLine,
  onPostInlineComment,
  canReview = false,
  draftFindings = [],
  onAddDraftFinding,
  onRemoveDraftFinding,
  onDiffStateChange,
  refreshNonce = 0,
  onDiffSummary,
}: PrDiffViewerProps) {
  const { colors } = useAppTheme();
  const { api, agents, copyText } = useBridgeStore();

  const [diff, setDiff] = useState<ItemDiffResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [unavailable, setUnavailable] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const [onlyFlagged, setOnlyFlagged] = useState(false);
  const [includeOldHead, setIncludeOldHead] = useState(false);
  const [expandedFiles, setExpandedFiles] = useState<Record<string, boolean>>({});
  const [fileLineLimits, setFileLineLimits] = useState<Record<string, number>>({});
  const [focusedPath, setFocusedPath] = useState<string | null>(null);

  // Custom single-line or multi-line diff highlight & inline composer state
  const [selection, setSelection] = useState<DiffSelectionRange | null>(null);
  const [pickingRangeEnd, setPickingRangeEnd] = useState(false);
  const [inlineMode, setInlineMode] = useState<InlineComposerMode>(
    onPostInlineComment ? 'comment' : 'finding',
  );
  const [inlineCommentText, setInlineCommentText] = useState('');
  const [postingInlineComment, setPostingInlineComment] = useState(false);
  const [inlineSeverity, setInlineSeverity] = useState<FindingSeverity>('medium');
  const [inlineSummary, setInlineSummary] = useState('');
  const [inlineFix, setInlineFix] = useState('');

  const canDraftInline = Boolean(canReview && onAddDraftFinding);
  const canPostCommentInline = Boolean(onPostInlineComment);
  const canInteractWithLine = Boolean(canDraftInline || canPostCommentInline || onCommentOnLine);

  const [removedOldLine, setRemovedOldLine] = useState<number | null>(null);
  const [singleDeletedAnchorRef, setSingleDeletedAnchorRef] = useState<string | null>(null);

  const clearSelection = useCallback(() => {
    setSelection(null);
    setPickingRangeEnd(false);
    setRemovedOldLine(null);
    setSingleDeletedAnchorRef(null);
    setInlineCommentText('');
    setInlineSummary('');
    setInlineFix('');
  }, []);

  const handleLinePress = (
    file: DiffFile,
    hunk: DiffHunk,
    hunkIdx: number,
    lineIdx: number,
    lineNumber: number | null,
    shiftPressed = false,
  ) => {
    if (!canInteractWithLine) return;
    const preferOld = file.status === 'deleted';
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }

    // Extend active selection into a custom multi-line range on range-pick mode or Shift+Click
    if (
      selection &&
      selection.filePath === file.path &&
      selection.hunkIdx === hunkIdx &&
      (pickingRangeEnd || shiftPressed)
    ) {
      setSelection(extendSelectionInHunk(selection, hunk, lineIdx, preferOld));
      setPickingRangeEnd(false);
      setRemovedOldLine(null);
      setSingleDeletedAnchorRef(null);
      return;
    }

    // Tapping the exact single selected line again toggles it closed
    if (
      selection &&
      selection.filePath === file.path &&
      selection.hunkIdx === hunkIdx &&
      selection.startLineIdx === lineIdx &&
      selection.endLineIdx === lineIdx
    ) {
      clearSelection();
      return;
    }

    const draftTarget = resolveDiffLineDraftTarget(file, hunkIdx, lineIdx);
    if (canPostCommentInline || canDraftInline) {
      setSelection(
        createSingleLineSelection(
          file.path,
          hunkIdx,
          lineIdx,
          draftTarget.lineNumber ?? lineNumber,
        ),
      );
      setPickingRangeEnd(false);
      setRemovedOldLine(draftTarget.removedOldLine);
      setSingleDeletedAnchorRef(
        draftTarget.removedOldLine !== null ? draftTarget.fileLine : null,
      );
      setInlineMode(canPostCommentInline ? 'comment' : 'finding');
      setInlineCommentText('');
      setInlineSeverity('medium');
      setInlineSummary('');
      setInlineFix('');
      return;
    }
    onCommentOnLine?.(file.path, draftTarget.lineNumber ?? lineNumber, draftTarget.lineNumber ?? lineNumber);
  };

  const handleLineLongPress = (
    file: DiffFile,
    hunk: DiffHunk,
    hunkIdx: number,
    lineIdx: number,
    lineNumber: number | null,
  ) => {
    if (!canInteractWithLine) return;
    const preferOld = file.status === 'deleted';
    if (Platform.OS !== 'web') {
      void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light).catch(() => {});
    }
    if (selection && selection.filePath === file.path && selection.hunkIdx === hunkIdx) {
      setSelection(extendSelectionInHunk(selection, hunk, lineIdx, preferOld));
      setPickingRangeEnd(false);
      setRemovedOldLine(null);
      setSingleDeletedAnchorRef(null);
      return;
    }
    setSelection(createSingleLineSelection(file.path, hunkIdx, lineIdx, lineNumber));
    setPickingRangeEnd(true);
    setRemovedOldLine(null);
    setSingleDeletedAnchorRef(null);
    setInlineMode(canPostCommentInline ? 'comment' : 'finding');
  };

  const handleStepSelection = (file: DiffFile, hunk: DiffHunk, delta: 1 | -1) => {
    if (!selection) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    setSelection(stepSelectionEnd(selection, hunk, delta, file.status === 'deleted'));
    setPickingRangeEnd(false);
    setRemovedOldLine(null);
    setSingleDeletedAnchorRef(null);
  };

  const activeSelectionRef = selection
    ? selection.startLineIdx === selection.endLineIdx && singleDeletedAnchorRef
      ? singleDeletedAnchorRef
      : formatSelectionRef(selection)
    : '';

  const handleSaveInlineDraft = () => {
    if (!selection || !onAddDraftFinding) return;
    const trimmed = inlineSummary.trim();
    if (!trimmed) return;
    onAddDraftFinding({
      file_line: activeSelectionRef,
      severity: inlineSeverity,
      summary: formatDraftSummaryWithRemovedLine(trimmed, removedOldLine),
      fix: inlineFix.trim() || undefined,
      anchorFilePath: selection.filePath,
      anchorLineKey: `${selection.hunkIdx}:${selection.endLineIdx}`,
    });
    clearSelection();
  };

  const handleSubmitInlineComment = async () => {
    if (!selection || !onPostInlineComment || postingInlineComment) return;
    const trimmed = inlineCommentText.trim();
    if (!trimmed) return;
    setPostingInlineComment(true);
    try {
      await onPostInlineComment({
        fileLine: formatSelectionRef(selection),
        body: trimmed,
      });
      clearSelection();
    } finally {
      setPostingInlineComment(false);
    }
  };

  const requestNonceRef = useRef(0);
  const prUrl = sanitizeHttpUrl(item.pr_url);

  const findAgentName = useCallback(
    (id: string) => {
      const a = agents.find((entry) => entry.agent_id === id);
      return a?.display_name || id;
    },
    [agents],
  );

  const canLoadDiff = item.kind === 'pr' && Boolean(item.head_sha || item.pr_number);

  const loadDiff = useCallback(async () => {
    if (!canLoadDiff) return;
    const nonce = requestNonceRef.current + 1;
    requestNonceRef.current = nonce;
    setLoading(true);
    setErrorMsg(null);
    setUnavailable(false);
    try {
      const data = await api.getItemDiff(item.id);
      if (requestNonceRef.current !== nonce) return;
      setDiff(data);
    } catch (err) {
      if (requestNonceRef.current !== nonce) return;
      if (err instanceof ApiError && (err.status === 404 || err.status === 501)) {
        setUnavailable(true);
        setDiff(null);
      } else {
        setErrorMsg(err instanceof Error ? err.message : 'Failed to load PR diff');
      }
    } finally {
      if (requestNonceRef.current === nonce) {
        setLoading(false);
      }
    }
  }, [api, canLoadDiff, item.id]);

  useEffect(() => {
    void loadDiff();
  }, [loadDiff, item.head_sha, refreshNonce]);

  useEffect(() => {
    if (!onDiffStateChange) return;
    if (!diff || diff.item_id !== item.id) {
      onDiffStateChange(null);
      return;
    }
    onDiffStateChange({
      stale: Boolean(diff.stale),
      diffHeadSha: diff.head_sha,
      remoteHeadSha: diff.current_head_sha ?? null,
    });
  }, [diff, item.id, onDiffStateChange]);

  useEffect(() => {
    if (!onDiffSummary) return;
    if (!diff) {
      onDiffSummary(null);
      return;
    }
    onDiffSummary({
      filesCount: diff.files.length,
      additions: diff.total_additions,
      deletions: diff.total_deletions,
    });
  }, [diff, onDiffSummary]);

  const anchorIndex = useMemo(() => {
    if (!diff) {
      return {
        byFilePath: {},
        unmatched: [],
        totalAnchored: 0,
        currentHeadAnchored: 0,
        oldHeadCount: 0,
      };
    }
    return indexReviewFindingsOnDiff(diff.files, reviews, diff.head_sha, includeOldHead);
  }, [diff, includeOldHead, reviews]);

  // Smart default file expansion when a new diff head loads.
  const initializedKeyRef = useRef<string>('');
  useEffect(() => {
    if (!diff) return;
    const key = `${diff.item_id}:${diff.head_sha}`;
    if (initializedKeyRef.current === key) return;
    initializedKeyRef.current = key;

    const next: Record<string, boolean> = {};
    const flaggedPaths = diff.files
      .filter((f) => (anchorIndex.byFilePath[f.path]?.totalCount ?? 0) > 0)
      .map((f) => f.path);

    if (flaggedPaths.length > 0) {
      for (const p of flaggedPaths.slice(0, 8)) {
        next[p] = true;
      }
    } else {
      let expandedCount = 0;
      let lineBudget = 0;
      for (const f of diff.files) {
        if (f.binary) continue;
        const lines = f.hunks.reduce((sum, h) => sum + h.lines.length, 0);
        if (expandedCount === 0 || (expandedCount < 3 && lineBudget + lines <= 240)) {
          next[f.path] = true;
          expandedCount += 1;
          lineBudget += lines;
        }
      }
    }
    setExpandedFiles(next);
    setFileLineLimits({});
    clearSelection();
    setOnlyFlagged(false);
    setFocusedPath(null);
  }, [anchorIndex.byFilePath, clearSelection, diff]);

  if (!canLoadDiff) return null;

  const flaggedFilesCount = diff
    ? diff.files.filter((f) => (anchorIndex.byFilePath[f.path]?.totalCount ?? 0) > 0).length
    : 0;

  const effectiveOnlyFlagged = onlyFlagged && flaggedFilesCount > 0;

  const visibleFiles: DiffFile[] = diff
    ? effectiveOnlyFlagged
      ? diff.files.filter((f) => (anchorIndex.byFilePath[f.path]?.totalCount ?? 0) > 0)
      : diff.files
    : [];

  const allExpanded =
    visibleFiles.length > 0 && visibleFiles.every((f) => Boolean(expandedFiles[f.path]));

  const toggleFile = (path: string) => {
    setExpandedFiles((prev) => ({ ...prev, [path]: !prev[path] }));
  };

  const handleToggleAllFiles = () => {
    if (!diff) return;
    const target = !allExpanded;
    const next: Record<string, boolean> = {};
    for (const f of diff.files) {
      next[f.path] = target;
    }
    setExpandedFiles(next);
  };

  const handleJumpToFile = (path: string) => {
    if (onlyFlagged && (anchorIndex.byFilePath[path]?.totalCount ?? 0) === 0) {
      setOnlyFlagged(false);
    }
    const targetFile = diff?.files.find((f) => f.path === path);
    const anchors = anchorIndex.byFilePath[path];
    if (targetFile && anchors) {
      let deepestFlatIdx = -1;
      let runningIdx = 0;
      for (let hIdx = 0; hIdx < targetFile.hunks.length; hIdx += 1) {
        const hunk = targetFile.hunks[hIdx];
        for (let lIdx = 0; lIdx < hunk.lines.length; lIdx += 1) {
          if (anchors.byLineKey[`${hIdx}:${lIdx}`]?.length) {
            deepestFlatIdx = runningIdx;
          }
          runningIdx += 1;
        }
      }
      if (deepestFlatIdx >= INITIAL_FILE_LINE_CAP) {
        const needed = Math.min(runningIdx, deepestFlatIdx + 20);
        setFileLineLimits((prev) => ({
          ...prev,
          [path]: Math.max(prev[path] ?? INITIAL_FILE_LINE_CAP, needed),
        }));
      }
    }
    setExpandedFiles((prev) => ({ ...prev, [path]: true }));
    setFocusedPath(path);
  };

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: anchorIndex.currentHeadAnchored > 0 ? colors.warningBorder : colors.border,
        padding: spacing.md,
        gap: spacing.sm,
      }}
    >
      {/* Header */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.xs,
        }}
      >
        <Pressable
          accessibilityRole="button"
          onPress={() => setCollapsed((c) => !c)}
          style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}
        >
          <Icon name="code-branch" size={15} color={colors.accent} />
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            PR Diff & Anchored Findings
          </Text>
          {diff ? (
            <>
              <Text
                style={[
                  typography.mono,
                  { color: colors.success, fontSize: 12, fontWeight: '700' },
                ]}
              >
                {`+${diff.total_additions}`}
              </Text>
              <Text
                style={[
                  typography.mono,
                  { color: colors.danger, fontSize: 12, fontWeight: '700' },
                ]}
              >
                {`-${diff.total_deletions}`}
              </Text>
              <Badge label={`${diff.total_files} files`} tone="neutral" />
              {anchorIndex.totalAnchored > 0 ? (
                <Badge
                  label={`${anchorIndex.totalAnchored} inline ${anchorIndex.totalAnchored === 1 ? 'finding' : 'findings'}`}
                  tone="warning"
                  icon="alert"
                />
              ) : null}
            </>
          ) : null}
          <Icon
            name={collapsed ? 'chevron-down' : 'chevron-up'}
            size={14}
            color={colors.textMuted}
          />
        </Pressable>

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          {diff ? (
            <Badge
              label={`${diff.base_ref}…${shortSha(diff.head_sha, 7)}`}
              tone="muted"
              mono
            />
          ) : null}
          {diff ? (
            <Badge
              label={diff.source === 'local_git' ? 'Local git' : 'GitHub'}
              tone="muted"
            />
          ) : null}
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Refresh PR diff"
            disabled={loading}
            onPress={() => void loadDiff()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              paddingHorizontal: spacing.sm,
              paddingVertical: 4,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surfaceRaised,
              opacity: loading ? 0.5 : pressed ? 0.75 : 1,
            })}
          >
            {loading ? (
              <ActivityIndicator size="small" color={colors.accent} />
            ) : (
              <Icon name="refresh" size={12} color={colors.accent} />
            )}
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              Refresh
            </Text>
          </Pressable>
        </View>
      </View>

      {collapsed ? null : loading && !diff ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            gap: spacing.sm,
            paddingVertical: spacing.md,
          }}
        >
          <ActivityIndicator size="small" color={colors.accent} />
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Loading unified diff from hub…
          </Text>
        </View>
      ) : unavailable ? (
        <View
          style={{
            backgroundColor: colors.surfaceRaised,
            borderRadius: radius.sm,
            borderWidth: 1,
            borderColor: colors.borderSubtle,
            padding: spacing.md,
            gap: spacing.xs,
          }}
        >
          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 18 }]}>
            In-app PR diff viewing requires a hub build with GET /api/items/:id/diff. Review findings remain visible in the Reviews section below.
          </Text>
          {prUrl ? (
            <Pressable
              accessibilityRole="link"
              onPress={() => void Linking.openURL(`${prUrl}/files`)}
              style={{ flexDirection: 'row', alignItems: 'center', gap: 5, alignSelf: 'flex-start' }}
            >
              <Icon name="external-link" size={13} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                Open diff on GitHub
              </Text>
            </Pressable>
          ) : null}
        </View>
      ) : errorMsg ? (
        <View
          style={{
            backgroundColor: colors.dangerSoft,
            borderRadius: radius.sm,
            borderWidth: 1,
            borderColor: colors.dangerBorder,
            padding: spacing.sm,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <Text style={[typography.caption, { color: colors.danger, flex: 1 }]}>{errorMsg}</Text>
          <Pressable
            accessibilityRole="button"
            onPress={() => void loadDiff()}
            style={{
              paddingHorizontal: spacing.sm,
              paddingVertical: 4,
              borderRadius: radius.xs,
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
            }}
          >
            <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
              Retry
            </Text>
          </Pressable>
        </View>
      ) : !diff ? null : (
        <View style={{ gap: spacing.sm }}>
          {/* Stale head warning */}
          {diff.stale ? (
            <View
              style={{
                backgroundColor: colors.warningSoft,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.warningBorder,
                paddingHorizontal: spacing.sm,
                paddingVertical: spacing.xs,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
                flexWrap: 'wrap',
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
                <Icon name="alert" size={13} color={colors.warning} />
                <Text style={[typography.caption, { color: colors.warning, flex: 1 }]}>
                  {diff.current_head_sha
                    ? `PR head moved to ${shortSha(diff.current_head_sha, 8)} while loading this diff.`
                    : 'PR head moved while loading this diff.'}
                </Text>
              </View>
              <Pressable
                accessibilityRole="button"
                onPress={() => void loadDiff()}
                style={{
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 4,
                  borderRadius: radius.xs,
                  backgroundColor: colors.surface,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                }}
              >
                <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                  Reload latest
                </Text>
              </Pressable>
            </View>
          ) : null}

          {/* Truncation warning */}
          {diff.truncated ? (
            <View
              style={{
                backgroundColor: colors.surfaceRaised,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
                paddingHorizontal: spacing.sm,
                paddingVertical: spacing.xs,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
                flexWrap: 'wrap',
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, flex: 1 }]}>
                {`Showing ${diff.files.length} of ${diff.total_files} changed files (diff capped at hub limit for fast rendering).`}
              </Text>
              {prUrl ? (
                <Pressable
                  accessibilityRole="link"
                  onPress={() => void Linking.openURL(`${prUrl}/files`)}
                  style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}
                >
                  <Icon name="external-link" size={12} color={colors.accent} />
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                    Full diff on GitHub
                  </Text>
                </Pressable>
              ) : null}
            </View>
          ) : null}

          {/* Controls row: filter + old-head toggle + expand/collapse */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
              <Pressable
                accessibilityRole="button"
                onPress={() => setOnlyFlagged(false)}
                style={{
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 4,
                  borderRadius: radius.full,
                  backgroundColor: !effectiveOnlyFlagged ? colors.accentSoft : colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: !effectiveOnlyFlagged ? colors.accentBorder : colors.border,
                }}
              >
                <Text
                  style={[
                    typography.caption,
                    {
                      color: !effectiveOnlyFlagged ? colors.accent : colors.textSecondary,
                      fontWeight: '600',
                    },
                  ]}
                >
                  {`All (${diff.files.length})`}
                </Text>
              </Pressable>

              {flaggedFilesCount > 0 ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setOnlyFlagged(true)}
                  style={{
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 4,
                    borderRadius: radius.full,
                    backgroundColor: onlyFlagged ? colors.warningSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: onlyFlagged ? colors.warningBorder : colors.border,
                  }}
                >
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: onlyFlagged ? colors.warning : colors.textSecondary,
                        fontWeight: '600',
                      },
                    ]}
                  >
                    {`Flagged (${flaggedFilesCount})`}
                  </Text>
                </Pressable>
              ) : null}

              {anchorIndex.oldHeadCount > 0 ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setIncludeOldHead((v) => !v)}
                  style={{
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 4,
                    borderRadius: radius.full,
                    backgroundColor: includeOldHead ? colors.neutralSoft : colors.surfaceRaised,
                    borderWidth: 1,
                    borderColor: includeOldHead ? colors.accentBorder : colors.border,
                  }}
                >
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: includeOldHead ? colors.accent : colors.textMuted,
                        fontWeight: '600',
                      },
                    ]}
                  >
                    {includeOldHead
                      ? `Hide old-head (${anchorIndex.oldHeadCount})`
                      : `Show old-head (${anchorIndex.oldHeadCount})`}
                  </Text>
                </Pressable>
              ) : null}
            </View>

            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              {canInteractWithLine ? (
                <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                  Tap a line to comment · hold to highlight range
                </Text>
              ) : null}
              {visibleFiles.length > 0 ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={handleToggleAllFiles}
                  style={{
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 4,
                    borderRadius: radius.xs,
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.surfaceRaised,
                  }}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    {allExpanded ? 'Collapse all' : 'Expand all'}
                  </Text>
                </Pressable>
              ) : null}
            </View>
          </View>

          {/* Horizontal Changed-Files Jump Strip */}
          {diff.files.length > 1 ? (
            <ScrollView
              horizontal
              showsHorizontalScrollIndicator={false}
              contentContainerStyle={{ gap: 6, paddingVertical: 2 }}
            >
              {diff.files.map((file) => {
                const meta = statusMeta(file.status, file.binary);
                const anchors = anchorIndex.byFilePath[file.path];
                const isSelected = focusedPath === file.path;
                const isExpanded = Boolean(expandedFiles[file.path]);
                return (
                  <Pressable
                    key={file.path}
                    accessibilityRole="button"
                    onPress={() => handleJumpToFile(file.path)}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 5,
                      borderRadius: radius.sm,
                      backgroundColor: isSelected
                        ? colors.accentSoft
                        : isExpanded
                          ? colors.surfaceRaised
                          : colors.surfaceMuted,
                      borderWidth: 1,
                      borderColor: isSelected
                        ? colors.accentBorder
                        : (anchors?.totalCount ?? 0) > 0
                          ? colors.warningBorder
                          : colors.borderSubtle,
                    }}
                  >
                    <Text
                      style={[
                        typography.mono,
                        {
                          fontSize: 10,
                          fontWeight: '700',
                          color:
                            meta.tone === 'success'
                              ? colors.success
                              : meta.tone === 'danger'
                                ? colors.danger
                                : meta.tone === 'accent'
                                  ? colors.accent
                                  : colors.textMuted,
                        },
                      ]}
                    >
                      {meta.short}
                    </Text>
                    <Text
                      numberOfLines={1}
                      style={[
                        typography.mono,
                        {
                          fontSize: 11.5,
                          color: isSelected ? colors.accent : colors.text,
                          maxWidth: 180,
                        },
                      ]}
                    >
                      {fileBasename(file.path)}
                    </Text>
                    {anchors && anchors.totalCount > 0 ? (
                      <View
                        style={{
                          paddingHorizontal: 5,
                          paddingVertical: 1,
                          borderRadius: radius.full,
                          backgroundColor:
                            anchors.highestSeverity === 'critical' ||
                            anchors.highestSeverity === 'high'
                              ? colors.dangerSoft
                              : colors.warningSoft,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              fontSize: 10,
                              fontWeight: '700',
                              color:
                                anchors.highestSeverity === 'critical' ||
                                anchors.highestSeverity === 'high'
                                  ? colors.danger
                                  : colors.warning,
                            },
                          ]}
                        >
                          {String(anchors.totalCount)}
                        </Text>
                      </View>
                    ) : null}
                  </Pressable>
                );
              })}
            </ScrollView>
          ) : null}

          {/* Diff Files List */}
          {visibleFiles.length === 0 ? (
            <Text style={[typography.caption, { color: colors.textMuted, paddingVertical: spacing.xs }]}>
              {onlyFlagged
                ? 'No files match the current finding filter.'
                : 'No changed files reported for this PR head.'}
            </Text>
          ) : (
            <View style={{ gap: spacing.sm }}>
              {visibleFiles.map((file) => {
                const isExpanded = Boolean(expandedFiles[file.path]);
                const meta = statusMeta(file.status, file.binary);
                const anchors = anchorIndex.byFilePath[file.path];
                const isFocused = focusedPath === file.path;
                const fileLineLimit = fileLineLimits[file.path] ?? INITIAL_FILE_LINE_CAP;
                const visibleSlice =
                  isExpanded && !file.binary && file.hunks.length > 0
                    ? sliceFileHunksByLineLimit(file, anchors, fileLineLimit)
                    : null;
                const indexedDrafts =
                  isExpanded && draftFindings.length > 0
                    ? indexDraftFindingsWithHighlights(file, draftFindings)
                    : undefined;
                const indexedComments =
                  isExpanded && messages.length > 0
                    ? indexInlineCommentsForFile(file, messages)
                    : undefined;
                const fileHighlightTones = isExpanded
                  ? buildFileHighlightTones(
                      file,
                      anchors,
                      indexedDrafts?.highlightedTones,
                      indexedComments?.highlightedLineKeys,
                    )
                  : {};
                const activeFileComposerKey =
                  selection?.filePath === file.path
                    ? `${selection.hunkIdx}:${selection.endLineIdx}`
                    : null;

                return (
                  <View
                    key={file.path}
                    style={{
                      backgroundColor: colors.codeBg,
                      borderRadius: radius.sm,
                      borderCurve: 'continuous',
                      borderWidth: 1,
                      borderColor: isFocused
                        ? colors.accentBorder
                        : (anchors?.totalCount ?? 0) > 0
                          ? colors.warningBorder
                          : colors.border,
                      overflow: 'hidden',
                    }}
                  >
                    {/* File Header */}
                    <View
                      style={{
                        backgroundColor: colors.surfaceRaised,
                        paddingHorizontal: spacing.sm,
                        paddingVertical: spacing.xs,
                        borderBottomWidth: isExpanded ? 1 : 0,
                        borderBottomColor: colors.borderSubtle,
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.xs,
                      }}
                    >
                      <Pressable
                        accessibilityRole="button"
                        onPress={() => toggleFile(file.path)}
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          gap: 6,
                          flex: 1,
                          minWidth: 0,
                          paddingVertical: 2,
                        }}
                      >
                        <Icon
                          name={isExpanded ? 'chevron-down' : 'chevron-right'}
                          size={13}
                          color={colors.textMuted}
                        />
                        <Badge label={meta.label} tone={meta.tone} />
                        {file.binary && file.status !== 'binary' ? (
                          <Badge label="Binary" tone="muted" />
                        ) : null}
                        <Text
                          numberOfLines={1}
                          selectable
                          style={[
                            typography.mono,
                            { color: colors.text, fontSize: 12, fontWeight: '600', flex: 1 },
                          ]}
                        >
                          {file.old_path && file.old_path !== file.path
                            ? `${file.old_path} → ${file.path}`
                            : file.path}
                        </Text>
                      </Pressable>

                      <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                        {file.additions > 0 ? (
                          <Text style={[typography.mono, { color: colors.success, fontSize: 11.5 }]}>
                            {`+${file.additions}`}
                          </Text>
                        ) : null}
                        {file.deletions > 0 ? (
                          <Text style={[typography.mono, { color: colors.danger, fontSize: 11.5 }]}>
                            {`-${file.deletions}`}
                          </Text>
                        ) : null}
                        {anchors && anchors.totalCount > 0 && anchors.highestSeverity ? (
                          <Badge
                            label={`${anchors.totalCount}`}
                            tone={severityTone(anchors.highestSeverity)}
                            icon="alert"
                          />
                        ) : null}
                        <Pressable
                          accessibilityRole="button"
                          accessibilityLabel={`Copy ${file.path}`}
                          onPress={() => void copyText(file.path, 'Copied file path')}
                          style={{ padding: 4 }}
                        >
                          <Icon name="copy" size={12} color={colors.textMuted} />
                        </Pressable>
                      </View>
                    </View>

                    {/* Expanded File Body */}
                    {isExpanded ? (
                      <View>
                        {/* File-level findings (not matched to a specific visible hunk line) */}
                        {anchors && anchors.fileLevel.length > 0 ? (
                          <View>
                            {anchors.fileLevel.map((entry) => (
                              <AnchoredFindingCard
                                key={entry.id}
                                entry={entry}
                                reviewerName={findAgentName(entry.reviewerId)}
                              />
                            ))}
                          </View>
                        ) : null}

                        {file.binary ? (
                          <View style={{ padding: spacing.md }}>
                            <Text style={[typography.caption, { color: colors.textMuted }]}>
                              Binary file changed (no textual diff available).
                            </Text>
                          </View>
                        ) : file.hunks.length === 0 ? (
                          <View style={{ padding: spacing.md }}>
                            <Text style={[typography.caption, { color: colors.textMuted }]}>
                              No textual line changes (file renamed or mode changed).
                            </Text>
                          </View>
                        ) : (
                          <>
                            {(visibleSlice?.hunks ?? []).map(({ hunk, hIdx, visibleLines }) => {
                              const segments = segmentHunkByFindings(
                                hunk,
                                hIdx,
                                anchors,
                                visibleLines,
                                indexedDrafts?.byLineKey,
                                indexedComments?.byLineKey,
                                activeFileComposerKey,
                              );
                              return (
                                <View key={`${file.path}-h-${hIdx}`}>
                                  {/* Hunk header */}
                                  <View
                                    style={{
                                      backgroundColor: colors.surfaceMuted,
                                      paddingHorizontal: spacing.sm,
                                      paddingVertical: 3,
                                      borderTopWidth: hIdx === 0 ? 0 : 1,
                                      borderBottomWidth: 1,
                                      borderColor: colors.borderSubtle,
                                    }}
                                  >
                                    <Text
                                      numberOfLines={1}
                                      style={[
                                        typography.mono,
                                        { color: colors.textMuted, fontSize: 11 },
                                      ]}
                                    >
                                      {hunk.header}
                                    </Text>
                                  </View>

                                  {/* Hunk code segments interleaved with full-width anchored finding cards */}
                                  {segments.map((seg, sIdx) => (
                                    <View key={`${file.path}-h-${hIdx}-s-${sIdx}`}>
                                      <ScrollView
                                        horizontal
                                        nestedScrollEnabled
                                        showsHorizontalScrollIndicator={false}
                                        contentContainerStyle={{ minWidth: '100%' }}
                                      >
                                        <View style={{ minWidth: '100%' }}>
                                          {seg.lines.map(({ line, lineIdx }) => {
                                            const isAdd = line.kind === 'add';
                                            const isDel = line.kind === 'del';
                                            const lineKey = `${hIdx}:${lineIdx}`;
                                            const inSelection = isLineInSelection(
                                              selection,
                                              file.path,
                                              hIdx,
                                              lineIdx,
                                            );
                                            const isSelStart =
                                              inSelection && selection?.startLineIdx === lineIdx;
                                            const isSelEnd =
                                              inSelection && selection?.endLineIdx === lineIdx;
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
                                                accessibilityRole={
                                                  canInteractWithLine ? 'button' : 'none'
                                                }
                                                accessibilityLabel={
                                                  commentLineNum !== null
                                                    ? `Highlight line ${file.path}:${commentLineNum}`
                                                    : undefined
                                                }
                                                disabled={!canInteractWithLine}
                                                delayLongPress={240}
                                                onPress={(e) => {
                                                  const shift = Boolean(
                                                    (e?.nativeEvent as { shiftKey?: boolean } | undefined)
                                                      ?.shiftKey,
                                                  );
                                                  handleLinePress(
                                                    file,
                                                    hunk,
                                                    hIdx,
                                                    lineIdx,
                                                    commentLineNum,
                                                    shift,
                                                  );
                                                }}
                                                onLongPress={() =>
                                                  handleLineLongPress(
                                                    file,
                                                    hunk,
                                                    hIdx,
                                                    lineIdx,
                                                    commentLineNum,
                                                  )
                                                }
                                                style={({ pressed }) => ({
                                                  flexDirection: 'row',
                                                  alignItems: 'flex-start',
                                                  backgroundColor: pressed
                                                    ? colors.accentSoft
                                                    : rowBg,
                                                  borderLeftWidth: 3,
                                                  borderLeftColor: leftBarColor,
                                                  borderTopWidth: isSelStart ? 1 : 0,
                                                  borderTopColor: isSelStart
                                                    ? colors.accentBorder
                                                    : 'transparent',
                                                  borderBottomWidth: isSelEnd ? 1 : 0,
                                                  borderBottomColor: isSelEnd
                                                    ? colors.accentBorder
                                                    : 'transparent',
                                                  paddingRight: spacing.md,
                                                })}
                                              >
                                                <View
                                                  style={{
                                                    flexDirection: 'row',
                                                    alignItems: 'center',
                                                    paddingHorizontal: 6,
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
                                                        width: 34,
                                                        textAlign: 'right',
                                                        color: inSelection
                                                          ? colors.accent
                                                          : colors.textMuted,
                                                        fontWeight: inSelection ? '700' : '400',
                                                        fontSize: 11,
                                                        lineHeight: 18,
                                                        paddingRight: 5,
                                                      },
                                                    ]}
                                                  >
                                                    {formatLineNumber(line.old_line)}
                                                  </Text>
                                                  <Text
                                                    style={[
                                                      typography.mono,
                                                      {
                                                        width: 34,
                                                        textAlign: 'right',
                                                        color: inSelection
                                                          ? colors.accent
                                                          : colors.textMuted,
                                                        fontWeight: inSelection ? '700' : '400',
                                                        fontSize: 11,
                                                        lineHeight: 18,
                                                      },
                                                    ]}
                                                  >
                                                    {formatLineNumber(line.new_line)}
                                                  </Text>
                                                </View>

                                                <Text
                                                  style={[
                                                    typography.mono,
                                                    {
                                                      width: 18,
                                                      textAlign: 'center',
                                                      color: prefixColor,
                                                      fontSize: 12,
                                                      lineHeight: 18,
                                                      fontWeight: '700',
                                                      paddingVertical: 1,
                                                    },
                                                  ]}
                                                >
                                                  {prefix}
                                                </Text>

                                                <Text
                                                  selectable={Platform.OS === 'web'}
                                                  style={[
                                                    typography.mono,
                                                    {
                                                      color: colors.text,
                                                      fontSize: 12,
                                                      lineHeight: 18,
                                                      paddingVertical: 1,
                                                      flexShrink: 0,
                                                    },
                                                  ]}
                                                >
                                                  {line.text.length > 0 ? line.text : ' '}
                                                </Text>
                                              </Pressable>
                                            );
                                          })}
                                        </View>
                                      </ScrollView>

                                      {seg.trailingFindings.map((entry) => (
                                        <AnchoredFindingCard
                                          key={entry.id}
                                          entry={entry}
                                          reviewerName={findAgentName(entry.reviewerId)}
                                        />
                                      ))}

                                      {seg.trailingDrafts.map((draft) => (
                                        <View
                                          key={draft.id}
                                          style={{
                                            backgroundColor: colors.accentSoft,
                                            borderTopWidth: 1,
                                            borderBottomWidth: 1,
                                            borderLeftWidth: 3,
                                            borderColor: colors.accentBorder,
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
                                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                                              <Badge label="DRAFT" tone="accent" />
                                              <Badge
                                                label={draft.severity.toUpperCase()}
                                                tone={severityTone(draft.severity)}
                                              />
                                              <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                                                {draft.file_line}
                                              </Text>
                                            </View>
                                            {onRemoveDraftFinding ? (
                                              <Pressable
                                                accessibilityRole="button"
                                                accessibilityLabel="Remove draft finding"
                                                onPress={() => onRemoveDraftFinding(draft.id)}
                                              >
                                                <Icon name="close" size={14} color={colors.textMuted} />
                                              </Pressable>
                                            ) : null}
                                          </View>
                                          <Text style={[typography.subhead, { color: colors.text }]}>
                                            {draft.summary}
                                          </Text>
                                          {draft.fix ? (
                                            <Text style={[typography.caption, { color: colors.textSecondary }]}>
                                              {`Suggested fix: ${draft.fix}`}
                                            </Text>
                                          ) : null}
                                        </View>
                                      ))}

                                      {seg.trailingComments.map((comment) => (
                                        <View
                                          key={`c-${comment.seq}`}
                                          style={{
                                            backgroundColor:
                                              comment.authorRole === 'admin'
                                                ? colors.humanSoft
                                                : colors.surface,
                                            borderTopWidth: 1,
                                            borderBottomWidth: 1,
                                            borderLeftWidth: 3,
                                            borderColor:
                                              comment.authorRole === 'admin'
                                                ? colors.humanBorder
                                                : colors.borderSubtle,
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
                                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                                              <Text style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
                                                {comment.authorDisplay || findAgentName(comment.authorId)}
                                              </Text>
                                              {comment.authorRole === 'admin' ? (
                                                <Badge label="Human" tone="accent" icon="shield" />
                                              ) : null}
                                              <Text style={[typography.mono, { color: colors.accent, fontSize: 11 }]}>
                                                {comment.fileLine}
                                              </Text>
                                            </View>
                                            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                                              {formatRelativeTime(comment.createdAt)}
                                            </Text>
                                          </View>
                                          <RichText content={comment.body} />
                                        </View>
                                      ))}

                                      {seg.trailingComposerKey && selection ? (
                                        <View
                                          style={{
                                            backgroundColor: colors.surface,
                                            borderTopWidth: 1,
                                            borderBottomWidth: 1,
                                            borderLeftWidth: 3,
                                            borderColor: colors.accentBorder,
                                            borderLeftColor: colors.accent,
                                            paddingHorizontal: spacing.md,
                                            paddingVertical: spacing.sm,
                                            gap: spacing.xs + 2,
                                          }}
                                        >
                                          {/* Highlighted Range Header & Custom Range Stepper Controls */}
                                          <View
                                            style={{
                                              flexDirection: 'row',
                                              alignItems: 'center',
                                              justifyContent: 'space-between',
                                              gap: spacing.xs,
                                              flexWrap: 'wrap',
                                            }}
                                          >
                                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap', flex: 1 }}>
                                              <Text
                                                numberOfLines={1}
                                                style={[
                                                  typography.mono,
                                                  { color: colors.accent, fontSize: 11.5, fontWeight: '700' },
                                                ]}
                                              >
                                                {removedOldLine !== null
                                                  ? `${activeSelectionRef} (removed old L${removedOldLine})`
                                                  : activeSelectionRef}
                                              </Text>
                                              <Badge
                                                label={
                                                  selectionLineCount(selection) === 1
                                                    ? '1 line'
                                                    : `${selectionLineCount(selection)} lines`
                                                }
                                                tone="accent"
                                              />
                                            </View>

                                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                                              <Pressable
                                                accessibilityRole="button"
                                                accessibilityLabel="Shrink highlighted range"
                                                disabled={selection.endLineIdx <= selection.startLineIdx}
                                                onPress={() => handleStepSelection(file, hunk, -1)}
                                                style={{
                                                  paddingHorizontal: 6,
                                                  paddingVertical: 2,
                                                  borderRadius: radius.xs,
                                                  borderWidth: 1,
                                                  borderColor: colors.border,
                                                  backgroundColor: colors.surfaceRaised,
                                                  opacity:
                                                    selection.endLineIdx <= selection.startLineIdx
                                                      ? 0.4
                                                      : 1,
                                                }}
                                              >
                                                <Text style={[typography.mono, { fontSize: 11, color: colors.textSecondary, fontWeight: '700' }]}>
                                                  -1
                                                </Text>
                                              </Pressable>
                                              <Pressable
                                                accessibilityRole="button"
                                                accessibilityLabel="Extend highlighted range"
                                                disabled={selection.endLineIdx >= hunk.lines.length - 1}
                                                onPress={() => handleStepSelection(file, hunk, 1)}
                                                style={{
                                                  paddingHorizontal: 6,
                                                  paddingVertical: 2,
                                                  borderRadius: radius.xs,
                                                  borderWidth: 1,
                                                  borderColor: colors.border,
                                                  backgroundColor: colors.surfaceRaised,
                                                  opacity:
                                                    selection.endLineIdx >= hunk.lines.length - 1
                                                      ? 0.4
                                                      : 1,
                                                }}
                                              >
                                                <Text style={[typography.mono, { fontSize: 11, color: colors.textSecondary, fontWeight: '700' }]}>
                                                  +1
                                                </Text>
                                              </Pressable>
                                              <Pressable
                                                accessibilityRole="button"
                                                onPress={() => setPickingRangeEnd((v) => !v)}
                                                style={{
                                                  paddingHorizontal: 7,
                                                  paddingVertical: 2,
                                                  borderRadius: radius.xs,
                                                  borderWidth: 1,
                                                  borderColor: pickingRangeEnd
                                                    ? colors.accentBorder
                                                    : colors.border,
                                                  backgroundColor: pickingRangeEnd
                                                    ? colors.accentSoft
                                                    : colors.surfaceRaised,
                                                }}
                                              >
                                                <Text
                                                  style={[
                                                    typography.caption,
                                                    {
                                                      fontSize: 11,
                                                      color: pickingRangeEnd
                                                        ? colors.accent
                                                        : colors.textSecondary,
                                                      fontWeight: '600',
                                                    },
                                                  ]}
                                                >
                                                  {pickingRangeEnd ? 'Tap end line…' : 'Range'}
                                                </Text>
                                              </Pressable>
                                              <Pressable
                                                accessibilityRole="button"
                                                accessibilityLabel="Copy highlighted lines"
                                                onPress={() =>
                                                  void copyText(
                                                    extractSelectionSnippet(hunk, selection),
                                                    'Copied highlighted code',
                                                  )
                                                }
                                                style={{ padding: 3 }}
                                              >
                                                <Icon name="copy" size={13} color={colors.textMuted} />
                                              </Pressable>
                                              <Pressable
                                                accessibilityRole="button"
                                                accessibilityLabel="Close inline composer"
                                                onPress={clearSelection}
                                                style={{ padding: 3 }}
                                              >
                                                <Icon name="close" size={14} color={colors.textMuted} />
                                              </Pressable>
                                            </View>
                                          </View>

                                          {removedOldLine !== null ? (
                                            <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                                              {`Removed old L${removedOldLine} — anchors to ${activeSelectionRef} and notes (removed old L${removedOldLine}).`}
                                            </Text>
                                          ) : null}

                                          {/* Mode Switcher: Inline Comment vs Review Finding */}
                                          {canPostCommentInline && canDraftInline ? (
                                            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                                              {(
                                                [
                                                  { key: 'comment', label: 'Inline Comment' },
                                                  { key: 'finding', label: 'Review Finding' },
                                                ] as const
                                              ).map((m) => {
                                                const active = inlineMode === m.key;
                                                return (
                                                  <Pressable
                                                    key={m.key}
                                                    accessibilityRole="button"
                                                    onPress={() => setInlineMode(m.key)}
                                                    style={{
                                                      paddingHorizontal: spacing.sm,
                                                      paddingVertical: 4,
                                                      borderRadius: radius.sm,
                                                      borderWidth: 1,
                                                      borderColor: active
                                                        ? colors.accentBorder
                                                        : colors.border,
                                                      backgroundColor: active
                                                        ? colors.accentSoft
                                                        : colors.surfaceRaised,
                                                    }}
                                                  >
                                                    <Text
                                                      style={[
                                                        typography.caption,
                                                        {
                                                          color: active
                                                            ? colors.accent
                                                            : colors.textSecondary,
                                                          fontWeight: active ? '700' : '500',
                                                        },
                                                      ]}
                                                    >
                                                      {m.label}
                                                    </Text>
                                                  </Pressable>
                                                );
                                              })}
                                            </View>
                                          ) : null}

                                          {inlineMode === 'comment' && canPostCommentInline ? (
                                            <>
                                              <TextInput
                                                value={inlineCommentText}
                                                onChangeText={setInlineCommentText}
                                                placeholder="Leave an inline comment on the highlighted lines…"
                                                placeholderTextColor={colors.textMuted}
                                                multiline
                                                style={[
                                                  typography.subhead,
                                                  {
                                                    color: colors.text,
                                                    backgroundColor: colors.canvas,
                                                    borderWidth: 1,
                                                    borderColor: colors.border,
                                                    borderRadius: radius.xs,
                                                    paddingHorizontal: spacing.sm,
                                                    paddingVertical: 6,
                                                    minHeight: 48,
                                                  },
                                                ]}
                                              />
                                              <View
                                                style={{
                                                  flexDirection: 'row',
                                                  alignItems: 'center',
                                                  justifyContent: 'space-between',
                                                  gap: spacing.xs,
                                                  flexWrap: 'wrap',
                                                }}
                                              >
                                                {onCommentOnLine ? (
                                                  <Pressable
                                                    accessibilityRole="button"
                                                    onPress={() => {
                                                      const sel = selection;
                                                      clearSelection();
                                                      onCommentOnLine(
                                                        sel.filePath,
                                                        sel.startLineNumber,
                                                        sel.endLineNumber,
                                                      );
                                                    }}
                                                  >
                                                    <Text
                                                      style={[
                                                        typography.caption,
                                                        { color: colors.textSecondary, fontWeight: '600' },
                                                      ]}
                                                    >
                                                      Open in Discussion →
                                                    </Text>
                                                  </Pressable>
                                                ) : (
                                                  <View />
                                                )}
                                                <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                                                  <Pressable
                                                    accessibilityRole="button"
                                                    onPress={clearSelection}
                                                    style={{
                                                      paddingHorizontal: spacing.sm + 2,
                                                      paddingVertical: 5,
                                                      borderRadius: radius.xs,
                                                      borderWidth: 1,
                                                      borderColor: colors.border,
                                                      backgroundColor: colors.surfaceRaised,
                                                    }}
                                                  >
                                                    <Text style={[typography.caption, { color: colors.textSecondary }]}>
                                                      Cancel
                                                    </Text>
                                                  </Pressable>
                                                  <Pressable
                                                    accessibilityRole="button"
                                                    disabled={
                                                      postingInlineComment || !inlineCommentText.trim()
                                                    }
                                                    onPress={() => void handleSubmitInlineComment()}
                                                    style={{
                                                      paddingHorizontal: spacing.sm + 2,
                                                      paddingVertical: 5,
                                                      borderRadius: radius.xs,
                                                      backgroundColor: colors.accent,
                                                      opacity:
                                                        postingInlineComment || !inlineCommentText.trim()
                                                          ? 0.45
                                                          : 1,
                                                    }}
                                                  >
                                                    <Text
                                                      style={[
                                                        typography.caption,
                                                        { color: colors.onAccent, fontWeight: '700' },
                                                      ]}
                                                    >
                                                      {postingInlineComment
                                                        ? 'Posting…'
                                                        : 'Post Comment'}
                                                    </Text>
                                                  </Pressable>
                                                </View>
                                              </View>
                                            </>
                                          ) : (
                                            <>
                                              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                                                {DRAFT_SEVERITIES.map((sev) => {
                                                  const selected = inlineSeverity === sev.value;
                                                  return (
                                                    <Pressable
                                                      key={sev.value}
                                                      accessibilityRole="button"
                                                      onPress={() => setInlineSeverity(sev.value)}
                                                      style={{
                                                        paddingHorizontal: spacing.sm,
                                                        paddingVertical: 3,
                                                        borderRadius: radius.full,
                                                        backgroundColor: selected
                                                          ? sev.tone === 'danger'
                                                            ? colors.dangerSoft
                                                            : sev.tone === 'warning'
                                                              ? colors.warningSoft
                                                              : colors.accentSoft
                                                          : colors.surfaceRaised,
                                                        borderWidth: 1,
                                                        borderColor: selected
                                                          ? sev.tone === 'danger'
                                                            ? colors.dangerBorder
                                                            : sev.tone === 'warning'
                                                              ? colors.warningBorder
                                                              : colors.accentBorder
                                                          : colors.border,
                                                      }}
                                                    >
                                                      <Text
                                                        style={[
                                                          typography.caption,
                                                          {
                                                            color: selected
                                                              ? sev.tone === 'danger'
                                                                ? colors.danger
                                                                : sev.tone === 'warning'
                                                                  ? colors.warning
                                                                  : colors.accent
                                                              : colors.textSecondary,
                                                            fontWeight: selected ? '700' : '500',
                                                          },
                                                        ]}
                                                      >
                                                        {sev.label}
                                                      </Text>
                                                    </Pressable>
                                                  );
                                                })}
                                              </View>

                                              <TextInput
                                                value={inlineSummary}
                                                onChangeText={setInlineSummary}
                                                placeholder="Describe the finding on the highlighted lines…"
                                                placeholderTextColor={colors.textMuted}
                                                multiline
                                                style={[
                                                  typography.subhead,
                                                  {
                                                    color: colors.text,
                                                    backgroundColor: colors.canvas,
                                                    borderWidth: 1,
                                                    borderColor: colors.border,
                                                    borderRadius: radius.xs,
                                                    paddingHorizontal: spacing.sm,
                                                    paddingVertical: 6,
                                                    minHeight: 48,
                                                  },
                                                ]}
                                              />
                                              <TextInput
                                                value={inlineFix}
                                                onChangeText={setInlineFix}
                                                placeholder="Optional suggested fix…"
                                                placeholderTextColor={colors.textMuted}
                                                style={[
                                                  typography.caption,
                                                  {
                                                    color: colors.text,
                                                    backgroundColor: colors.canvas,
                                                    borderWidth: 1,
                                                    borderColor: colors.border,
                                                    borderRadius: radius.xs,
                                                    paddingHorizontal: spacing.sm,
                                                    paddingVertical: 5,
                                                  },
                                                ]}
                                              />
                                              <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.xs }}>
                                                <Pressable
                                                  accessibilityRole="button"
                                                  onPress={clearSelection}
                                                  style={{
                                                    paddingHorizontal: spacing.sm + 2,
                                                    paddingVertical: 5,
                                                    borderRadius: radius.xs,
                                                    borderWidth: 1,
                                                    borderColor: colors.border,
                                                    backgroundColor: colors.surfaceRaised,
                                                  }}
                                                >
                                                  <Text style={[typography.caption, { color: colors.textSecondary }]}>
                                                    Cancel
                                                  </Text>
                                                </Pressable>
                                                <Pressable
                                                  accessibilityRole="button"
                                                  disabled={!inlineSummary.trim()}
                                                  onPress={handleSaveInlineDraft}
                                                  style={{
                                                    paddingHorizontal: spacing.sm + 2,
                                                    paddingVertical: 5,
                                                    borderRadius: radius.xs,
                                                    backgroundColor: colors.accent,
                                                    opacity: inlineSummary.trim() ? 1 : 0.45,
                                                  }}
                                                >
                                                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                                                    Add to Draft Review
                                                  </Text>
                                                </Pressable>
                                              </View>
                                            </>
                                          )}
                                        </View>
                                      ) : null}
                                    </View>
                                  ))}
                                </View>
                              );
                            })}

                            {visibleSlice && visibleSlice.hiddenLines > 0 ? (
                              <View
                                style={{
                                  backgroundColor: colors.surfaceRaised,
                                  paddingHorizontal: spacing.sm,
                                  paddingVertical: spacing.xs,
                                  borderTopWidth: 1,
                                  borderTopColor: colors.borderSubtle,
                                  flexDirection: 'row',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  flexWrap: 'wrap',
                                  gap: spacing.xs,
                                }}
                              >
                                <Text style={[typography.caption, { color: colors.textMuted }]}>
                                  {visibleSlice.hiddenFindings > 0
                                    ? `Showing ${visibleSlice.renderedLines} of ${visibleSlice.totalLines} lines · ${visibleSlice.hiddenFindings} ${visibleSlice.hiddenFindings === 1 ? 'finding' : 'findings'} below`
                                    : `Showing ${visibleSlice.renderedLines} of ${visibleSlice.totalLines} lines`}
                                </Text>
                                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                                  <Pressable
                                    accessibilityRole="button"
                                    onPress={() =>
                                      setFileLineLimits((prev) => ({
                                        ...prev,
                                        [file.path]:
                                          (prev[file.path] ?? INITIAL_FILE_LINE_CAP) +
                                          SHOW_MORE_LINE_STEP,
                                      }))
                                    }
                                    style={{
                                      paddingHorizontal: spacing.sm,
                                      paddingVertical: 4,
                                      borderRadius: radius.xs,
                                      backgroundColor: colors.accentSoft,
                                      borderWidth: 1,
                                      borderColor: colors.accentBorder,
                                    }}
                                  >
                                    <Text
                                      style={[
                                        typography.caption,
                                        { color: colors.accent, fontWeight: '700' },
                                      ]}
                                    >
                                      {visibleSlice.hiddenLines <= SHOW_MORE_LINE_STEP
                                        ? `Show remaining ${visibleSlice.hiddenLines} lines`
                                        : `Show +${SHOW_MORE_LINE_STEP} lines`}
                                    </Text>
                                  </Pressable>
                                  {visibleSlice.hiddenLines > SHOW_MORE_LINE_STEP ? (
                                    <Pressable
                                      accessibilityRole="button"
                                      onPress={() =>
                                        setFileLineLimits((prev) => ({
                                          ...prev,
                                          [file.path]: visibleSlice.totalLines,
                                        }))
                                      }
                                      style={{
                                        paddingHorizontal: spacing.sm,
                                        paddingVertical: 4,
                                        borderRadius: radius.xs,
                                        backgroundColor: colors.surface,
                                        borderWidth: 1,
                                        borderColor: colors.border,
                                      }}
                                    >
                                      <Text
                                        style={[
                                          typography.caption,
                                          { color: colors.textSecondary, fontWeight: '600' },
                                        ]}
                                      >
                                        {`Show all (${visibleSlice.totalLines})`}
                                      </Text>
                                    </Pressable>
                                  ) : null}
                                </View>
                              </View>
                            ) : null}
                          </>
                        )}

                        {file.truncated ? (
                          <View
                            style={{
                              backgroundColor: colors.surfaceMuted,
                              paddingHorizontal: spacing.sm,
                              paddingVertical: spacing.xs,
                              borderTopWidth: 1,
                              borderTopColor: colors.borderSubtle,
                              flexDirection: 'row',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: spacing.xs,
                            }}
                          >
                            <Text style={[typography.caption, { color: colors.textMuted }]}>
                              File diff truncated at hub line limit.
                            </Text>
                            {prUrl ? (
                              <Pressable
                                accessibilityRole="link"
                                onPress={() => void Linking.openURL(`${prUrl}/files`)}
                                style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}
                              >
                                <Icon name="external-link" size={12} color={colors.accent} />
                                <Text
                                  style={[
                                    typography.caption,
                                    { color: colors.accent, fontWeight: '600' },
                                  ]}
                                >
                                  View on GitHub
                                </Text>
                              </Pressable>
                            ) : null}
                          </View>
                        ) : null}
                      </View>
                    ) : null}
                  </View>
                );
              })}
            </View>
          )}
        </View>
      )}
    </View>
  );
}
