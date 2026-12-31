import type { AgentPresence } from '@/types/bridge';

/**
 * Default number of newest replies initially rendered inside a long thread.
 * Older replies stay collapsed behind a 1-tap "Load earlier replies" control (while remaining
 * 100% searchable and deep-linkable), keeping UIKit view counts tiny even on 500+ reply threads.
 */
export const INITIAL_VISIBLE_THREAD_REPLIES = 35;

/** Number of earlier replies revealed per tap of "Load earlier". */
export const THREAD_LOAD_OLDER_STEP = 40;

export function computeInitialVisibleStart(
  totalReplies: number,
  initialWindow = INITIAL_VISIBLE_THREAD_REPLIES,
): number {
  if (totalReplies <= initialWindow) return 0;
  return totalReplies - initialWindow;
}

export function expandEarlierWindow(
  currentStart: number,
  step = THREAD_LOAD_OLDER_STEP,
): number {
  return Math.max(0, currentStart - Math.max(1, step));
}

/**
 * Ensures `targetAllIndex` (in the full chronological replies list) is inside the rendered
 * window `[visibleStart, totalReplies)` with a small buffer of preceding context replies.
 */
export function revealReplyIndex(
  currentStart: number,
  targetAllIndex: number,
  contextBefore = 3,
): number {
  if (targetAllIndex < 0) return currentStart;
  if (targetAllIndex >= currentStart) return currentStart;
  return Math.max(0, targetAllIndex - Math.max(0, contextBefore));
}

export function toVisibleReplyIndex(allIndex: number, visibleStart: number): number {
  return allIndex - Math.max(0, visibleStart);
}

/**
 * Maps a chronological `allIndex` into the FlatList's `data` index for both chronological (Web)
 * and inverted (native iOS/Android) thread lists.
 */
export function toListIndex(
  allIndex: number,
  visibleStart: number,
  visibleLength: number,
  inverted: boolean,
): number {
  const visIdx = toVisibleReplyIndex(allIndex, visibleStart);
  if (visIdx < 0 || visIdx >= visibleLength) return -1;
  return inverted ? visibleLength - 1 - visIdx : visIdx;
}

/**
 * Builds a Map keyed by lowercased `agent_id` whose reference ONLY changes when an agent is
 * added/removed or its `display_name` / `avatar_url` changes.
 *
 * Ignoring transient presence fields (`last_seen`, `status_text`, `online`, `active_run_count`)
 * keeps `React.memo` on virtualized `MessageRow` and `ReadReceiptsStack` cells intact during
 * agent heartbeats and 2.5s run polling.
 */
export function reconcileAgentProfilesMap(
  prev: Map<string, AgentPresence>,
  agents: readonly AgentPresence[],
): Map<string, AgentPresence> {
  if (prev.size === agents.length) {
    let unchanged = true;
    for (let i = 0; i < agents.length; i += 1) {
      const next = agents[i];
      const existing = prev.get(next.agent_id.toLowerCase());
      if (
        !existing ||
        existing.agent_id !== next.agent_id ||
        existing.display_name !== next.display_name ||
        existing.avatar_url !== next.avatar_url
      ) {
        unchanged = false;
        break;
      }
    }
    if (unchanged) return prev;
  }

  const map = new Map<string, AgentPresence>();
  for (let i = 0; i < agents.length; i += 1) {
    const a = agents[i];
    map.set(a.agent_id.toLowerCase(), a);
  }
  return map;
}

export function shouldFoldRawMarkdown(rawText: string): boolean {
  const trimmed = rawText.trim();
  if (trimmed.length > 240) return true;
  return trimmed.split('\n').length > 4;
}

export function hasRichEmbedHint(raw: string): boolean {
  if (raw.includes('![')) return true;
  if (raw.includes('```')) {
    return /```(?:html|htm|bridge-html|html-preview|svg)\b/i.test(raw);
  }
  return false;
}

function isTableSep(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes('|') || !trimmed.includes('-')) return false;
  return /^\|?[\s:|-]+\|?$/.test(trimmed);
}

function hasNonEmptyAfter(lines: string[], startIndex: number): boolean {
  for (let idx = startIndex; idx < lines.length; idx += 1) {
    if ((lines[idx] ?? '').trim().length > 0) return true;
  }
  return false;
}

/**
 * Extracts only the first markdown block from a long message along with whether any non-empty
 * content remains after that slice, so collapsed `foldLong` cards avoid full-document parsing
 * while never showing a no-op "Show more" button.
 */
export function extractFirstBlockPreview(raw: string): {
  slice: string;
  hasMoreContent: boolean;
} {
  const normalized = raw.replace(/\r\n/g, '\n');
  const trimmedStart = normalized.replace(/^\s+/, '');
  if (!trimmedStart) return { slice: '', hasMoreContent: false };

  if (trimmedStart.startsWith('```')) {
    const closingIdx = trimmedStart.indexOf('\n```', 3);
    if (closingIdx !== -1 && closingIdx < 600) {
      const end = closingIdx + 4;
      return {
        slice: trimmedStart.slice(0, end),
        hasMoreContent: trimmedStart.slice(end).trim().length > 0,
      };
    }
    return {
      slice: `${trimmedStart.slice(0, 420)}\n\`\`\``,
      hasMoreContent: true,
    };
  }

  const lines = trimmedStart.split('\n');
  const firstLine = lines[0]?.trim() ?? '';

  if (/^(#{1,3})\s+/.test(firstLine)) {
    return {
      slice: lines[0] ?? '',
      hasMoreContent: hasNonEmptyAfter(lines, 1),
    };
  }

  if (firstLine.startsWith('>')) {
    const out: string[] = [];
    let i = 0;
    for (; i < lines.length && out.length < 4; i += 1) {
      if (!lines[i].trim().startsWith('>')) break;
      out.push(lines[i]);
    }
    return {
      slice: out.join('\n'),
      hasMoreContent: hasNonEmptyAfter(lines, i),
    };
  }

  if (/^([-*+]|\d+\.)\s+/.test(firstLine)) {
    const out: string[] = [];
    let i = 0;
    for (; i < lines.length && out.length < 3; i += 1) {
      if (!/^([-*+]|\d+\.)\s+/.test(lines[i].trim())) break;
      out.push(lines[i]);
    }
    return {
      slice: out.join('\n'),
      hasMoreContent: hasNonEmptyAfter(lines, i),
    };
  }

  if (firstLine.includes('|') && lines.length > 1 && isTableSep(lines[1])) {
    const out = [lines[0], lines[1]];
    let i = 2;
    for (; i < lines.length && out.length < 5; i += 1) {
      if (!lines[i].trim().includes('|')) break;
      out.push(lines[i]);
    }
    return {
      slice: out.join('\n'),
      hasMoreContent: hasNonEmptyAfter(lines, i),
    };
  }

  const para: string[] = [];
  let charCount = 0;
  let i = 0;
  for (; i < lines.length; i += 1) {
    const cur = lines[i].trim();
    if (
      !cur ||
      cur.startsWith('```') ||
      cur.startsWith('>') ||
      /^(#{1,3})\s+/.test(cur) ||
      /^([-*+]|\d+\.)\s+/.test(cur)
    ) {
      break;
    }
    para.push(lines[i]);
    charCount += lines[i].length + 1;
    if (para.length >= 5 || charCount >= 480) {
      i += 1;
      break;
    }
  }
  return {
    slice: para.join('\n'),
    hasMoreContent: hasNonEmptyAfter(lines, i),
  };
}

/**
 * Extracts only the first markdown block from a long message so collapsed `foldLong` cards
 * avoid running full-document regex parsing across multi-kilobyte reports during scrolling.
 */
export function extractFirstBlockSlice(raw: string): string {
  return extractFirstBlockPreview(raw).slice;
}
