import type { DiffFile, DiffHunk, DiffLine, FindingSeverity, Message } from '@/types/bridge';

export interface DiffSelectionRange {
  filePath: string;
  hunkIdx: number;
  anchorLineIdx: number;
  startLineIdx: number;
  endLineIdx: number;
  startLineNumber: number | null;
  endLineNumber: number | null;
}

export interface InlineDiffComment {
  seq: number;
  authorId: string;
  authorDisplay: string | null;
  authorRole?: string | null;
  createdAt: string;
  fileLine: string;
  body: string;
  startLine: number | null;
  endLine: number | null;
}

export interface FileInlineComments {
  byLineKey: Record<string, InlineDiffComment[]>;
  highlightedLineKeys: Record<string, true>;
  totalCount: number;
}

export type DiffHighlightTone = 'danger' | 'warning' | 'accent';

function lineDisplayNumber(line: DiffLine | undefined, preferOld: boolean): number | null {
  if (!line) return null;
  if (preferOld) {
    return line.old_line ?? line.new_line ?? null;
  }
  return line.new_line ?? line.old_line ?? null;
}

function resolveRangeNumbers(
  hunk: DiffHunk,
  startIdx: number,
  endIdx: number,
  preferOld: boolean,
): { startLineNumber: number | null; endLineNumber: number | null } {
  let first: number | null = null;
  let last: number | null = null;
  const clampedStart = Math.max(0, startIdx);
  const clampedEnd = Math.min(hunk.lines.length - 1, endIdx);
  for (let i = clampedStart; i <= clampedEnd; i += 1) {
    const num = lineDisplayNumber(hunk.lines[i], preferOld);
    if (num !== null) {
      if (first === null) first = num;
      last = num;
    }
  }
  return { startLineNumber: first, endLineNumber: last };
}

export interface DiffLineBound {
  lineIdx: number;
  top: number;
  bottom: number;
}

export function findLineIndexAtY(
  bounds: ReadonlyArray<DiffLineBound>,
  y: number,
): number | null {
  if (bounds.length === 0 || !Number.isFinite(y)) return null;
  if (y <= bounds[0].top) return bounds[0].lineIdx;
  const last = bounds[bounds.length - 1];
  if (y >= last.bottom) return last.lineIdx;

  let nearestLineIdx = bounds[0].lineIdx;
  let nearestDist = Number.POSITIVE_INFINITY;
  for (let i = 0; i < bounds.length; i += 1) {
    const b = bounds[i];
    if (y >= b.top && y <= b.bottom) {
      return b.lineIdx;
    }
    const mid = (b.top + b.bottom) * 0.5;
    const dist = Math.abs(y - mid);
    if (dist < nearestDist) {
      nearestDist = dist;
      nearestLineIdx = b.lineIdx;
    }
  }
  return nearestLineIdx;
}

export function setSelectionRangeInHunk(
  filePath: string,
  hunkIdx: number,
  hunk: DiffHunk,
  anchorLineIdx: number,
  targetLineIdx: number,
  preferOld = false,
): DiffSelectionRange {
  const maxIdx = Math.max(0, hunk.lines.length - 1);
  const clampedAnchor = Math.max(0, Math.min(maxIdx, anchorLineIdx));
  const clampedTarget = Math.max(0, Math.min(maxIdx, targetLineIdx));
  const startLineIdx = Math.min(clampedAnchor, clampedTarget);
  const endLineIdx = Math.max(clampedAnchor, clampedTarget);
  const { startLineNumber, endLineNumber } = resolveRangeNumbers(
    hunk,
    startLineIdx,
    endLineIdx,
    preferOld,
  );
  return {
    filePath,
    hunkIdx,
    anchorLineIdx: clampedAnchor,
    startLineIdx,
    endLineIdx,
    startLineNumber,
    endLineNumber,
  };
}

export function createSingleLineSelection(
  filePath: string,
  hunkIdx: number,
  lineIdx: number,
  lineNumber: number | null,
): DiffSelectionRange {
  return {
    filePath,
    hunkIdx,
    anchorLineIdx: lineIdx,
    startLineIdx: lineIdx,
    endLineIdx: lineIdx,
    startLineNumber: lineNumber,
    endLineNumber: lineNumber,
  };
}

export function extendSelectionInHunk(
  current: DiffSelectionRange,
  hunk: DiffHunk,
  targetLineIdx: number,
  preferOld = false,
): DiffSelectionRange {
  if (hunk.lines.length === 0) return current;
  const clampedTarget = Math.max(0, Math.min(hunk.lines.length - 1, targetLineIdx));
  const startLineIdx = Math.min(current.anchorLineIdx, clampedTarget);
  const endLineIdx = Math.max(current.anchorLineIdx, clampedTarget);
  const { startLineNumber, endLineNumber } = resolveRangeNumbers(
    hunk,
    startLineIdx,
    endLineIdx,
    preferOld,
  );
  return {
    ...current,
    startLineIdx,
    endLineIdx,
    startLineNumber,
    endLineNumber,
  };
}

export function stepSelectionEnd(
  current: DiffSelectionRange,
  hunk: DiffHunk,
  delta: 1 | -1,
  preferOld = false,
): DiffSelectionRange {
  if (hunk.lines.length === 0) return current;
  const nextEnd = Math.max(
    current.startLineIdx,
    Math.min(hunk.lines.length - 1, current.endLineIdx + delta),
  );
  const { startLineNumber, endLineNumber } = resolveRangeNumbers(
    hunk,
    current.startLineIdx,
    nextEnd,
    preferOld,
  );
  return {
    ...current,
    endLineIdx: nextEnd,
    startLineNumber,
    endLineNumber,
  };
}

export function isLineInSelection(
  selection: DiffSelectionRange | null,
  filePath: string,
  hunkIdx: number,
  lineIdx: number,
): boolean {
  if (!selection) return false;
  return (
    selection.filePath === filePath &&
    selection.hunkIdx === hunkIdx &&
    lineIdx >= selection.startLineIdx &&
    lineIdx <= selection.endLineIdx
  );
}

export function formatSelectionRef(selection: DiffSelectionRange): string {
  if (selection.startLineNumber === null) {
    return selection.filePath;
  }
  if (
    selection.endLineNumber !== null &&
    selection.endLineNumber !== selection.startLineNumber
  ) {
    const lo = Math.min(selection.startLineNumber, selection.endLineNumber);
    const hi = Math.max(selection.startLineNumber, selection.endLineNumber);
    return `${selection.filePath}:${lo}-${hi}`;
  }
  return `${selection.filePath}:${selection.startLineNumber}`;
}

export function selectionLineCount(selection: DiffSelectionRange): number {
  return Math.max(1, selection.endLineIdx - selection.startLineIdx + 1);
}

export function extractSelectionSnippet(
  hunk: DiffHunk,
  selection: DiffSelectionRange,
  maxLines = 10,
): string {
  const start = Math.max(0, selection.startLineIdx);
  const end = Math.min(hunk.lines.length - 1, selection.endLineIdx);
  const out: string[] = [];
  for (let i = start; i <= end && out.length < maxLines; i += 1) {
    const ln = hunk.lines[i];
    const prefix = ln.kind === 'add' ? '+' : ln.kind === 'del' ? '-' : ' ';
    out.push(`${prefix}${ln.text}`);
  }
  if (end - start + 1 > maxLines) {
    out.push(`... (${end - start + 1 - maxLines} more lines)`);
  }
  return out.join('\n');
}

function normalizePathLocal(raw: string): string {
  let s = raw.trim().replace(/^['"`]+|['"`]+$/g, '');
  s = s.replace(/\\/g, '/');
  while (s.startsWith('./')) s = s.slice(2);
  while (s.startsWith('/')) s = s.slice(1);
  if (s.startsWith('a/') || s.startsWith('b/')) {
    s = s.slice(2);
  }
  return s;
}

/**
 * Matches a line-anchored task thread comment starting with `` `path/to/file:12` `` or
 * `` `path/to/file:12-18` `` followed by commentary.
 */
export function parseLeadingInlineComment(body: string): {
  path: string;
  startLine: number;
  endLine: number;
  fileLine: string;
  commentBody: string;
} | null {
  const trimmed = body.trim();
  const match = trimmed.match(
    /^`([A-Za-z0-9_.\-/]+(?:\/[A-Za-z0-9_.\-]+|\.[A-Za-z0-9_]+)):(\d+)(?:-(\d+))?`\s+([\s\S]+)$/,
  );
  if (!match) return null;
  const path = normalizePathLocal(match[1]);
  const startLine = Number.parseInt(match[2], 10);
  const endLine = match[3] ? Number.parseInt(match[3], 10) : startLine;
  const commentBody = match[4].trim();
  if (!path || !Number.isFinite(startLine) || !commentBody) return null;
  const lo = Math.min(startLine, Number.isFinite(endLine) ? endLine : startLine);
  const hi = Math.max(startLine, Number.isFinite(endLine) ? endLine : startLine);
  const fileLine = hi !== lo ? `${path}:${lo}-${hi}` : `${path}:${lo}`;
  return { path, startLine: lo, endLine: hi, fileLine, commentBody };
}

/**
 * Collects all `"hunkIdx:lineIdx"` keys in `file` whose line number falls inside `[startLine, endLine]`,
 * plus the best trailing anchor key (the last matched line in the range so inline cards render right below).
 */
export function matchLineRangeKeysInFile(
  file: DiffFile,
  startLine: number,
  endLine: number | null,
): { keys: string[]; anchorKey: string | null } {
  const lo = Math.min(startLine, endLine ?? startLine);
  const hi = Math.max(startLine, endLine ?? startLine);
  const preferOld = file.status === 'deleted';
  const keys: string[] = [];

  for (let hIdx = 0; hIdx < file.hunks.length; hIdx += 1) {
    const hunk = file.hunks[hIdx];
    for (let lIdx = 0; lIdx < hunk.lines.length; lIdx += 1) {
      const ln = hunk.lines[lIdx];
      const num = preferOld ? ln.old_line : ln.new_line;
      if (typeof num === 'number' && num >= lo && num <= hi) {
        keys.push(`${hIdx}:${lIdx}`);
      }
    }
  }
  return {
    keys,
    anchorKey: keys.length > 0 ? keys[keys.length - 1] : null,
  };
}

export function indexInlineCommentsForFile(
  file: DiffFile,
  messages: ReadonlyArray<Message>,
): FileInlineComments {
  const byLineKey: Record<string, InlineDiffComment[]> = {};
  const highlightedLineKeys: Record<string, true> = {};
  let totalCount = 0;
  const normFile = normalizePathLocal(file.path);

  for (const msg of messages) {
    const parsed = parseLeadingInlineComment(msg.body);
    if (!parsed) continue;
    if (parsed.path !== normFile && !normFile.endsWith(`/${parsed.path}`)) continue;

    const matched = matchLineRangeKeysInFile(file, parsed.startLine, parsed.endLine);
    if (!matched.anchorKey) continue;

    for (const k of matched.keys) {
      highlightedLineKeys[k] = true;
    }
    if (!byLineKey[matched.anchorKey]) {
      byLineKey[matched.anchorKey] = [];
    }
    byLineKey[matched.anchorKey].push({
      seq: msg.seq,
      authorId: msg.author_id,
      authorDisplay: msg.author_display ?? null,
      authorRole: msg.author_role ?? null,
      createdAt: msg.created_at,
      fileLine: parsed.fileLine,
      body: parsed.commentBody,
      startLine: parsed.startLine,
      endLine: parsed.endLine,
    });
    totalCount += 1;
  }

  return { byLineKey, highlightedLineKeys, totalCount };
}

export function mergeHighlightTone(
  existing: DiffHighlightTone | undefined,
  incoming: DiffHighlightTone,
): DiffHighlightTone {
  const rank: Record<DiffHighlightTone, number> = { accent: 1, warning: 2, danger: 3 };
  if (!existing) return incoming;
  return rank[incoming] > rank[existing] ? incoming : existing;
}

export function severityToHighlightTone(sev: FindingSeverity): DiffHighlightTone {
  if (sev === 'critical' || sev === 'high') return 'danger';
  if (sev === 'medium') return 'warning';
  return 'accent';
}
