import type {
  DiffFile,
  DiffHunk,
  DiffLine,
  FindingSeverity,
  FindingState,
  ReviewFinding,
  ReviewRecord,
  ReviewVerdict,
} from '@/types/bridge';

export interface DiffLineDraftTarget {
  /** Serialized `path:new_line` (or `path:old_line` for fully deleted files, or `path` if no line exists). */
  fileLine: string;
  /** Resolved line number encoded in `fileLine`, or `null` when file-level only. */
  lineNumber: number | null;
  /** For `-` lines in non-deleted files, the removed `old_line` to note in the draft summary. */
  removedOldLine: number | null;
}

export interface DraftAnchorableItem {
  file_line: string;
  anchorFilePath?: string;
  anchorLineKey?: string;
}

/**
 * Finds the nearest line in `hunk` that has a valid `new_line`, preferring the nearest
 * following line (e.g. the replacement `+` or trailing context line) and falling back to
 * the nearest preceding line in the same hunk.
 */
export function findNearestNewLineInHunk(hunk: DiffHunk, lineIdx: number): number | null {
  for (let i = lineIdx + 1; i < hunk.lines.length; i += 1) {
    const nl = hunk.lines[i]?.new_line;
    if (typeof nl === 'number' && Number.isFinite(nl)) return nl;
  }
  for (let i = lineIdx - 1; i >= 0; i -= 1) {
    const nl = hunk.lines[i]?.new_line;
    if (typeof nl === 'number' && Number.isFinite(nl)) return nl;
  }
  return null;
}

/**
 * Resolves the serialized `file_line` target for a tapped diff row.
 * - Normal `+` / context lines serialize to `path:<new_line>`.
 * - Fully deleted files (`status === 'deleted'`) serialize to `path:<old_line>`.
 * - Deleted (`-`) lines inside non-deleted files serialize to the nearest `new_line` in
 *   the hunk (never the raw `old_line`, which would mis-anchor as a new line) and return
 *   `removedOldLine` so the caller can note it in the finding summary.
 */
export function resolveDiffLineDraftTarget(
  file: DiffFile,
  hunkIdx: number,
  lineIdx: number,
): DiffLineDraftTarget {
  const hunk = file.hunks[hunkIdx];
  const line = hunk?.lines[lineIdx];
  if (!hunk || !line) {
    return { fileLine: file.path, lineNumber: null, removedOldLine: null };
  }

  if (typeof line.new_line === 'number' && Number.isFinite(line.new_line)) {
    return {
      fileLine: `${file.path}:${line.new_line}`,
      lineNumber: line.new_line,
      removedOldLine: null,
    };
  }

  if (file.status === 'deleted') {
    const oldLine =
      typeof line.old_line === 'number' && Number.isFinite(line.old_line) ? line.old_line : null;
    return {
      fileLine: oldLine !== null ? `${file.path}:${oldLine}` : file.path,
      lineNumber: oldLine,
      removedOldLine: null,
    };
  }

  const nearestNew = findNearestNewLineInHunk(hunk, lineIdx);
  const removedOldLine =
    typeof line.old_line === 'number' && Number.isFinite(line.old_line) ? line.old_line : null;

  return {
    fileLine: nearestNew !== null ? `${file.path}:${nearestNew}` : file.path,
    lineNumber: nearestNew,
    removedOldLine,
  };
}

/**
 * Appends `(removed old L<n>)` to a draft finding summary when anchoring a `-` line in a
 * non-deleted file, avoiding duplicate annotations if already present.
 */
export function formatDraftSummaryWithRemovedLine(
  summary: string,
  removedOldLine: number | null,
): string {
  const trimmed = summary.trim();
  if (!trimmed || removedOldLine === null) return trimmed;
  const notePattern = new RegExp(`removed\\s+old\\s+L${removedOldLine}\\b`, 'i');
  if (notePattern.test(trimmed)) return trimmed;
  return `${trimmed} (removed old L${removedOldLine})`;
}

function isValidLineKeyForFile(file: DiffFile, lineKey: string): boolean {
  const parts = lineKey.split(':');
  if (parts.length !== 2) return false;
  const hIdx = Number(parts[0]);
  const lIdx = Number(parts[1]);
  if (!Number.isInteger(hIdx) || !Number.isInteger(lIdx)) return false;
  if (hIdx < 0 || hIdx >= file.hunks.length) return false;
  const hunk = file.hunks[hIdx];
  return lIdx >= 0 && lIdx < hunk.lines.length;
}

/**
 * Indexes in-session draft findings onto a diff file's `hunkIdx:lineIdx` keys.
 * Prefers the exact tapped `anchorLineKey` (when scoped to this file and in bounds) so
 * drafts on `-` lines stay pinned beneath the tapped row, and falls back to parsing
 * `file_line` for manually added or edited drafts.
 */
export function indexDraftFindingsForFile<T extends DraftAnchorableItem>(
  file: DiffFile,
  draftFindings: ReadonlyArray<T>,
): Record<string, T[]> {
  const byKey: Record<string, T[]> = {};
  if (draftFindings.length === 0) return byKey;
  const normFile = normalizeDiffPath(file.path);

  for (const draft of draftFindings) {
    if (
      draft.anchorLineKey &&
      draft.anchorFilePath &&
      normalizeDiffPath(draft.anchorFilePath) === normFile &&
      isValidLineKeyForFile(file, draft.anchorLineKey)
    ) {
      if (!byKey[draft.anchorLineKey]) byKey[draft.anchorLineKey] = [];
      byKey[draft.anchorLineKey].push(draft);
      continue;
    }

    const refs = parseFileLineReferences(draft.file_line);
    for (const ref of refs) {
      if (ref.startLine === null) continue;
      if (ref.path !== normFile && !normFile.endsWith(`/${ref.path}`)) continue;
      let matchedKey: string | null = null;
      for (let hIdx = 0; hIdx < file.hunks.length && !matchedKey; hIdx += 1) {
        const hunk = file.hunks[hIdx];
        for (let lIdx = 0; lIdx < hunk.lines.length; lIdx += 1) {
          const ln = hunk.lines[lIdx];
          if (
            ln.new_line === ref.startLine ||
            (file.status === 'deleted' && ln.old_line === ref.startLine)
          ) {
            matchedKey = `${hIdx}:${lIdx}`;
            break;
          }
        }
      }
      if (matchedKey) {
        if (!byKey[matchedKey]) byKey[matchedKey] = [];
        byKey[matchedKey].push(draft);
        break;
      }
    }
  }
  return byKey;
}

export interface ParsedFileLineRef {
  path: string;
  startLine: number | null;
  endLine: number | null;
}

export interface AnchoredFinding {
  id: string;
  reviewId: string;
  reviewerId: string;
  reviewerModel?: string | null;
  verdict: ReviewVerdict;
  reviewHeadSha: string;
  createdAt: string;
  isOldHead: boolean;
  finding: ReviewFinding;
  state: FindingState;
  matchedPath: string | null;
  anchorLine: number | null;
}

export interface FileAnchors {
  /** Findings keyed by `"${hunkIndex}:${lineIndex}"` so inline cards render right under the matched diff line. */
  byLineKey: Record<string, AnchoredFinding[]>;
  /** Findings matched to this file whose line wasn't inside a visible hunk (or had no line number). */
  fileLevel: AnchoredFinding[];
  totalCount: number;
  currentHeadCount: number;
  highestSeverity: FindingSeverity | null;
}

export interface DiffAnchorIndex {
  byFilePath: Record<string, FileAnchors>;
  unmatched: AnchoredFinding[];
  totalAnchored: number;
  currentHeadAnchored: number;
  oldHeadCount: number;
}

const SEVERITY_RANK: Record<FindingSeverity, number> = {
  critical: 4,
  high: 3,
  medium: 2,
  low: 1,
};

export function severityRank(sev: FindingSeverity): number {
  return SEVERITY_RANK[sev] ?? 0;
}

export function normalizeDiffPath(raw: string): string {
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
 * Parses Bridge review `file_line` strings into one or more `(path, startLine, endLine)` refs.
 * Supports real-world review formats such as:
 * - `crates/bridge-core/src/autopilot.rs:413-434`
 * - `app/src/components/autopilots-view.tsx:324-356,584`
 * - `crates/foo.rs:10 + crates/bar.rs:20-30`
 * - `crates/bridge-store/src/autopilots.rs:last_autopilot_fired_at_for_scope`
 * - `crates/bridge-core/src/autopilot.rs (UpdateAutopilotRule.target_agent)`
 */
export function parseFileLineReferences(fileLine: string): ParsedFileLineRef[] {
  const raw = fileLine.trim();
  if (!raw) return [];

  const refs: ParsedFileLineRef[] = [];
  const segments = raw.split(/\s+\+\s+/);

  for (const segment of segments) {
    const cleaned = segment
      .trim()
      .replace(/^['"`]+|['"`]+$/g, '')
      .replace(/\s*\([^)]*\)\s*/g, ' ')
      .trim();
    if (!cleaned) continue;

    // Match path with an extension (or slash-separated repo path), plus optional :line(-end)(,extra)
    const match = cleaned.match(
      /([A-Za-z0-9_.\-/]+(?:\/[A-Za-z0-9_.\-]+|\.[A-Za-z0-9_]+))(?::(\d+)(?:-(\d+))?(?:,\d+(?:-\d+)?)*)?/,
    );
    if (!match) continue;

    const path = normalizeDiffPath(match[1]);
    if (!path) continue;
    const startLine = match[2] ? Number.parseInt(match[2], 10) : null;
    const endLine = match[3] ? Number.parseInt(match[3], 10) : startLine;

    refs.push({
      path,
      startLine: Number.isFinite(startLine) ? startLine : null,
      endLine: Number.isFinite(endLine) ? endLine : null,
    });
  }

  return refs;
}

function findMatchingDiffFile(
  refPath: string,
  files: DiffFile[],
  normPathToFile: Map<string, DiffFile>,
): DiffFile | null {
  const norm = normalizeDiffPath(refPath);
  const direct = normPathToFile.get(norm);
  if (direct) return direct;

  // Fallback: match unique suffix (e.g. `autopilots-view.tsx` -> `app/src/components/autopilots-view.tsx`).
  const suffixMatches = files.filter((f) => {
    const np = normalizeDiffPath(f.path);
    const op = f.old_path ? normalizeDiffPath(f.old_path) : null;
    return (
      np === norm ||
      np.endsWith(`/${norm}`) ||
      (op !== null && (op === norm || op.endsWith(`/${norm}`)))
    );
  });
  return suffixMatches.length === 1 ? suffixMatches[0] : null;
}

function findBestLineKeyInFile(
  file: DiffFile,
  startLine: number,
  endLine: number | null,
): { lineKey: string; anchorLine: number } | null {
  const rangeEnd = endLine !== null && endLine >= startLine ? endLine : startLine;

  // Pass 1: exact match on `new_line === startLine`
  for (let hIdx = 0; hIdx < file.hunks.length; hIdx += 1) {
    const hunk = file.hunks[hIdx];
    for (let lIdx = 0; lIdx < hunk.lines.length; lIdx += 1) {
      const line: DiffLine = hunk.lines[lIdx];
      if (line.new_line === startLine) {
        return { lineKey: `${hIdx}:${lIdx}`, anchorLine: startLine };
      }
    }
  }

  // Pass 2: any `new_line` within `[startLine, rangeEnd]`
  for (let hIdx = 0; hIdx < file.hunks.length; hIdx += 1) {
    const hunk = file.hunks[hIdx];
    for (let lIdx = 0; lIdx < hunk.lines.length; lIdx += 1) {
      const line: DiffLine = hunk.lines[lIdx];
      if (
        typeof line.new_line === 'number' &&
        line.new_line >= startLine &&
        line.new_line <= rangeEnd
      ) {
        return { lineKey: `${hIdx}:${lIdx}`, anchorLine: line.new_line };
      }
    }
  }

  // Pass 3: only for fully deleted files (which have no `new_line` values), match `old_line`
  // within `[startLine, rangeEnd]`. For modified/added/renamed files, fall back to file-level
  // findings instead of risking pinning onto an unrelated deleted line sharing that old line #.
  if (file.status === 'deleted') {
    for (let hIdx = 0; hIdx < file.hunks.length; hIdx += 1) {
      const hunk = file.hunks[hIdx];
      for (let lIdx = 0; lIdx < hunk.lines.length; lIdx += 1) {
        const line: DiffLine = hunk.lines[lIdx];
        if (
          typeof line.old_line === 'number' &&
          line.old_line >= startLine &&
          line.old_line <= rangeEnd
        ) {
          return { lineKey: `${hIdx}:${lIdx}`, anchorLine: line.old_line };
        }
      }
    }
  }

  return null;
}

function sortFindings(list: AnchoredFinding[]): void {
  list.sort((a, b) => {
    if (a.isOldHead !== b.isOldHead) return a.isOldHead ? 1 : -1;
    const sevDiff = severityRank(b.finding.severity) - severityRank(a.finding.severity);
    if (sevDiff !== 0) return sevDiff;
    return b.createdAt.localeCompare(a.createdAt);
  });
}

/**
 * Indexes all findings from `reviews` onto `files` (pinning against `diffHeadSha`).
 * When `includeOldHead` is false, findings from older heads are counted in `oldHeadCount`
 * but omitted from inline overlays until toggled on.
 */
export function indexReviewFindingsOnDiff(
  files: DiffFile[],
  reviews: ReviewRecord[],
  diffHeadSha: string,
  includeOldHead: boolean,
): DiffAnchorIndex {
  const normHead = diffHeadSha.trim().toLowerCase();
  const byFilePath: Record<string, FileAnchors> = {};
  const normPathToFile = new Map<string, DiffFile>();

  for (const file of files) {
    byFilePath[file.path] = {
      byLineKey: {},
      fileLevel: [],
      totalCount: 0,
      currentHeadCount: 0,
      highestSeverity: null,
    };
    normPathToFile.set(normalizeDiffPath(file.path), file);
    if (file.old_path) {
      const normOld = normalizeDiffPath(file.old_path);
      if (!normPathToFile.has(normOld)) {
        normPathToFile.set(normOld, file);
      }
    }
  }

  const unmatched: AnchoredFinding[] = [];
  let totalAnchored = 0;
  let currentHeadAnchored = 0;
  let oldHeadCount = 0;

  for (const review of reviews) {
    const revSha = (review.head_sha || '').trim().toLowerCase();
    const isOldHead = Boolean(normHead && revSha && revSha !== normHead);

    for (let fIdx = 0; fIdx < review.findings.length; fIdx += 1) {
      const finding = review.findings[fIdx];
      const state = review.finding_updates?.find((u) => u.index === fIdx)?.state ?? 'open';
      if (isOldHead) {
        oldHeadCount += 1;
        if (!includeOldHead) continue;
      }

      const refs = parseFileLineReferences(finding.file_line);
      let matchedAnyFile = false;

      for (let rIdx = 0; rIdx < refs.length; rIdx += 1) {
        const ref = refs[rIdx];
        const targetFile = findMatchingDiffFile(ref.path, files, normPathToFile);
        if (!targetFile) continue;

        const bucket = byFilePath[targetFile.path];
        const lineMatch =
          ref.startLine !== null
            ? findBestLineKeyInFile(targetFile, ref.startLine, ref.endLine)
            : null;

        const anchored: AnchoredFinding = {
          id: `${review.id}:${fIdx}:${rIdx}`,
          reviewId: review.id,
          reviewerId: review.reviewer_id,
          reviewerModel: review.reviewer_model,
          verdict: review.verdict,
          reviewHeadSha: review.head_sha,
          createdAt: review.created_at,
          isOldHead,
          finding,
          state,
          matchedPath: targetFile.path,
          anchorLine: lineMatch ? lineMatch.anchorLine : ref.startLine,
        };

        if (lineMatch) {
          if (!bucket.byLineKey[lineMatch.lineKey]) {
            bucket.byLineKey[lineMatch.lineKey] = [];
          }
          bucket.byLineKey[lineMatch.lineKey].push(anchored);
        } else {
          bucket.fileLevel.push(anchored);
        }

        bucket.totalCount += 1;
        if (!isOldHead) {
          bucket.currentHeadCount += 1;
        }
        if (
          bucket.highestSeverity === null ||
          severityRank(finding.severity) > severityRank(bucket.highestSeverity)
        ) {
          bucket.highestSeverity = finding.severity;
        }

        if (!matchedAnyFile) {
          matchedAnyFile = true;
          totalAnchored += 1;
          if (!isOldHead) currentHeadAnchored += 1;
        }
      }

      if (!matchedAnyFile) {
        unmatched.push({
          id: `${review.id}:${fIdx}:unmatched`,
          reviewId: review.id,
          reviewerId: review.reviewer_id,
          reviewerModel: review.reviewer_model,
          verdict: review.verdict,
          reviewHeadSha: review.head_sha,
          createdAt: review.created_at,
          isOldHead,
          finding,
          state,
          matchedPath: null,
          anchorLine: null,
        });
      }
    }
  }

  for (const bucket of Object.values(byFilePath)) {
    sortFindings(bucket.fileLevel);
    for (const list of Object.values(bucket.byLineKey)) {
      sortFindings(list);
    }
  }
  sortFindings(unmatched);

  return {
    byFilePath,
    unmatched,
    totalAnchored,
    currentHeadAnchored,
    oldHeadCount,
  };
}

export interface DiffStaleness {
  /** True when the server marked the diff stale OR the displayed diff head differs from `item.head_sha`. */
  stale: boolean;
  /** True when `diff.head_sha` differs from `item.head_sha` (meaning Submit Approval targets a different head than displayed). */
  headMismatch: boolean;
  /** Newest known head SHA to display in stale warnings. */
  latestHeadSha: string | null;
}

/**
 * Determines whether a loaded PR diff is stale relative to both the server's `diff.stale` flag
 * and the current work item's `head_sha` (covering the window before a reload completes).
 */
export function resolveDiffStaleness(
  diff: {
    item_id: string;
    head_sha: string;
    stale: boolean;
    current_head_sha?: string | null;
  } | null,
  itemId: string,
  itemHeadSha?: string | null,
): DiffStaleness {
  if (!diff || diff.item_id !== itemId) {
    return { stale: false, headMismatch: false, latestHeadSha: null };
  }
  const normalizedDiffHead = diff.head_sha.trim().toLowerCase();
  const normalizedItemHead = itemHeadSha?.trim().toLowerCase() ?? '';
  const headMismatch = Boolean(
    normalizedDiffHead && normalizedItemHead && normalizedDiffHead !== normalizedItemHead,
  );
  const stale = Boolean(diff.stale || headMismatch);
  const latestHeadSha = headMismatch
    ? (itemHeadSha?.trim() || diff.current_head_sha?.trim() || null)
    : (diff.current_head_sha?.trim() || (diff.stale ? itemHeadSha?.trim() || null : null));
  return { stale, headMismatch, latestHeadSha };
}

export interface ItemHeadContext {
  itemId?: string;
  headSha?: string | null;
}

export interface ItemHeadTransition {
  nextContext: ItemHeadContext;
  itemChanged: boolean;
  headChangedOnSameItem: boolean;
  clearDrafts: boolean;
  clearDiffStaleInfo: boolean;
}

/**
 * Reconciles item/head transitions for `ItemDetailScreen`:
 * - Keeps the last non-null `itemId`/`headSha` across transient `null` items so drafts
 *   cannot carry over to another item.
 * - Clears `diffStaleInfo` only on `itemChanged`, never on `headChangedOnSameItem`, because
 *   React runs `PrDiffViewer`'s child effect before the parent effect in the same commit
 *   (clearing on head change would overwrite the fresh stale/mismatch warning).
 */
export function reconcileItemHeadContext(
  prev: ItemHeadContext,
  nextItemId?: string,
  nextHeadSha?: string | null,
): ItemHeadTransition {
  if (!nextItemId) {
    return {
      nextContext: prev,
      itemChanged: false,
      headChangedOnSameItem: false,
      clearDrafts: false,
      clearDiffStaleInfo: false,
    };
  }
  const itemChanged = Boolean(prev.itemId && prev.itemId !== nextItemId);
  const headChangedOnSameItem = Boolean(
    prev.itemId &&
      prev.itemId === nextItemId &&
      prev.headSha &&
      prev.headSha !== nextHeadSha,
  );
  return {
    nextContext: { itemId: nextItemId, headSha: nextHeadSha },
    itemChanged,
    headChangedOnSameItem,
    clearDrafts: itemChanged || headChangedOnSameItem,
    clearDiffStaleInfo: itemChanged,
  };
}
