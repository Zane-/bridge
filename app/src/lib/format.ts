import {
  type BridgeLinkTarget,
  isChannelSlug,
  parseBridgeRefToken,
  parseBridgeUrl,
} from '@/lib/bridge-links';
import { isTerminalPr } from '@/lib/pr-lifecycle';
import {
  extractFirstBlockPreview,
  hasRichEmbedHint,
  shouldFoldRawMarkdown,
} from '@/lib/thread-window';
import type {
  ItemStatus,
  MessageSource,
  Priority,
  ReviewBucket,
  ReviewSummary,
  ReviewVerdict,
  WorkItem,
} from '@/types/bridge';

export const STATUS_LABELS: Record<ItemStatus, string> = {
  backlog: 'Backlog',
  ready: 'Ready',
  in_progress: 'In Progress',
  in_review: 'In Review',
  changes_requested: 'Changes Requested',
  approved: 'Approved',
  merged: 'Merged',
  blocked: 'Blocked',
  closed: 'Closed',
};

export const BOARD_SEGMENTS: { key: string; label: string; statuses: ItemStatus[] }[] = [
  { key: 'in_review', label: 'In Review', statuses: ['in_review', 'approved'] },
  { key: 'in_progress', label: 'In Progress', statuses: ['in_progress', 'blocked'] },
  { key: 'changes_requested', label: 'Changes', statuses: ['changes_requested'] },
  { key: 'ready', label: 'Ready', statuses: ['ready'] },
  { key: 'backlog', label: 'Backlog', statuses: ['backlog'] },
  { key: 'done', label: 'Done', statuses: ['merged', 'closed'] },
];

export const DESKTOP_KANBAN_COLUMNS: {
  status: ItemStatus;
  label: string;
  hideWhenEmpty?: boolean;
}[] = [
  { status: 'backlog', label: 'Backlog', hideWhenEmpty: true },
  { status: 'ready', label: 'Ready' },
  { status: 'in_progress', label: 'In Progress' },
  { status: 'blocked', label: 'Blocked', hideWhenEmpty: true },
  { status: 'in_review', label: 'In Review' },
  { status: 'changes_requested', label: 'Changes' },
  { status: 'approved', label: 'Approved' },
  { status: 'merged', label: 'Merged' },
  { status: 'closed', label: 'Closed', hideWhenEmpty: true },
];

export const PRIORITY_ORDER: Record<Priority, number> = {
  P0: 0,
  P1: 1,
  P2: 2,
  P3: 3,
};

export const BUCKET_ORDER: Record<ReviewBucket, number> = {
  needs_owner: 0,
  needs_reviewer: 1,
  needs_author: 2,
  running: 3,
  ready: 4,
};

export function isItemResolved(status: ItemStatus): boolean {
  return status === 'merged' || status === 'closed';
}

export function buildItemStatusMap(items: readonly WorkItem[]): Map<string, ItemStatus> {
  const map = new Map<string, ItemStatus>();
  for (const item of items) {
    map.set(item.id, item.status);
  }
  return map;
}

export function countOpenDependencyBlockers(
  item: WorkItem,
  statusById: ReadonlyMap<string, ItemStatus>,
): number {
  if (!item.blocked_by?.length) return 0;
  let count = 0;
  for (const bid of item.blocked_by) {
    const status = statusById.get(bid);
    if (status && !isItemResolved(status)) {
      count += 1;
    }
  }
  return count;
}

/**
 * Returns `true` only when a work item genuinely needs operator attention.
 * Tasks with `status === 'blocked'` that are waiting on an open upstream `blocked_by` task
 * belong to a normal dependency chain and MUST NOT be flagged as "Needs You" / "Needs owner".
 */
export function itemNeedsOperator(
  item: WorkItem,
  summary: ReviewSummary | undefined,
  statusById: ReadonlyMap<string, ItemStatus>,
): boolean {
  if (item.archived_at || isItemResolved(item.status)) return false;
  if (item.status === 'blocked') {
    return countOpenDependencyBlockers(item, statusById) === 0;
  }
  return summary?.review_bucket === 'needs_owner';
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '0 B';
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) {
    const mb = bytes / (1024 * 1024);
    return `${Number.isInteger(mb) ? mb : mb.toFixed(1)} MB`;
  }
  const gb = bytes / (1024 * 1024 * 1024);
  return `${Number.isInteger(gb) ? gb : gb.toFixed(gb < 10 ? 2 : 1)} GB`;
}

/**
 * Returns true for synthetic after-the-fact "Send To..." wakeup messages (`external_ref: "sendto:..."`),
 * which wake target agents via the hub without cluttering human chat timelines.
 */
export function isHiddenSendToMessage(msg?: { external_ref?: string | null } | null): boolean {
  return Boolean(msg?.external_ref && msg.external_ref.startsWith('sendto:'));
}

/**
 * Extracts mentions recorded on a message that were not already written inline as `@...` in its body
 * (e.g. agents added after the fact via the "Send to..." overflow action).
 */
export function getAfterTheFactMentions(
  body: string,
  mentions: string[] | undefined,
  agentsById: Map<string, { agent_id: string; display_name?: string | null }>,
): string[] {
  if (!mentions || mentions.length === 0) return [];
  const stripped = body.replace(/```[\s\S]*?```/g, ' ').replace(/`[^`\n]+`/g, ' ');
  const inlineTokens = new Set<string>();
  const re = /(?:^|[^\w@])@([a-z0-9._-]+)/gi;
  let match: RegExpExecArray | null = re.exec(stripped);
  while (match) {
    if (match[1]) inlineTokens.add(match[1].toLowerCase());
    match = re.exec(stripped);
  }

  return mentions.filter((raw) => {
    const lower = raw.trim().replace(/^@+/, '').toLowerCase();
    if (!lower) return false;
    if (inlineTokens.has(lower)) return false;
    const prefix = lower.split(/[-_]/)[0];
    if (prefix && inlineTokens.has(prefix)) return false;
    const agent = agentsById.get(lower);
    const display = agent?.display_name?.trim().toLowerCase();
    if (display) {
      if (inlineTokens.has(display)) return false;
      const firstWord = display.split(/\s+/)[0];
      if (firstWord && inlineTokens.has(firstWord)) return false;
    }
    return true;
  });
}

export function sanitizeAttachmentOrHttpUrl(raw?: string | null): string | null {
  if (!raw || typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (/^\/api\/attachments\/[A-Za-z0-9-]{8,64}$/.test(trimmed)) {
    return trimmed;
  }
  return sanitizeHttpUrl(trimmed);
}

export function shortSha(sha?: string | null, length = 8): string {
  if (!sha) return '';
  return sha.trim().slice(0, length);
}

export function sanitizeHttpUrl(raw?: string | null): string | null {
  if (!raw || typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return parsed.href;
    }
    return null;
  } catch {
    return null;
  }
}

export function resolveRepoUrl(repo?: string | null): string | null {
  if (!repo) return null;
  const trimmed = repo.trim();
  if (!trimmed) return null;
  const direct = sanitizeHttpUrl(trimmed);
  if (direct) return direct;
  if (/^[a-zA-Z0-9._-]+\/[a-zA-Z0-9._-]+$/.test(trimmed)) {
    return `https://github.com/${trimmed}`;
  }
  return null;
}

export function formatRelativeTime(iso?: string | null, nowMs = Date.now()): string {
  if (!iso) return '';
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return iso;
  const diffSecs = Math.round((nowMs - ts) / 1000);
  if (Math.abs(diffSecs) < 10) return 'just now';
  if (diffSecs < 0) {
    const abs = Math.abs(diffSecs);
    if (abs < 60) return `in ${abs}s`;
    if (abs < 3600) return `in ${Math.floor(abs / 60)}m`;
    return `in ${Math.floor(abs / 3600)}h`;
  }
  if (diffSecs < 60) return `${diffSecs}s ago`;
  if (diffSecs < 3600) return `${Math.floor(diffSecs / 60)}m ago`;
  if (diffSecs < 86400) return `${Math.floor(diffSecs / 3600)}h ago`;
  if (diffSecs < 86400 * 30) return `${Math.floor(diffSecs / 86400)}d ago`;
  return iso.slice(0, 10);
}

export function formatClockTime(timestampMs: number | null): string {
  if (!timestampMs || !Number.isFinite(timestampMs)) return '--:--';
  const d = new Date(timestampMs);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

export function formatExactTimestamp(iso?: string | null): string {
  if (!iso) return '';
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return iso;
  const d = new Date(ts);
  const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  const month = months[d.getMonth()] ?? '';
  const day = d.getDate();
  const rawHours = d.getHours();
  const suffix = rawHours >= 12 ? 'PM' : 'AM';
  const hour12 = rawHours % 12 === 0 ? 12 : rawHours % 12;
  const mm = String(d.getMinutes()).padStart(2, '0');
  const ss = String(d.getSeconds()).padStart(2, '0');
  return `${month} ${day} · ${hour12}:${mm}:${ss} ${suffix}`;
}

export function formatDurationRemaining(iso?: string | null, nowMs = Date.now()): string {
  if (!iso) return '';
  const target = Date.parse(iso);
  if (!Number.isFinite(target)) return '';
  const diffMs = target - nowMs;
  if (diffMs <= 0) return 'expired';
  const secs = Math.ceil(diffMs / 1000);
  const hrs = Math.floor(secs / 3600);
  const mins = Math.floor((secs % 3600) / 60);
  const remSecs = secs % 60;
  if (hrs > 0) return `${hrs}h ${String(mins).padStart(2, '0')}m`;
  if (mins > 0) return `${mins}m ${String(remSecs).padStart(2, '0')}s`;
  return `${remSecs}s`;
}

export function getInitials(label?: string | null, fallback = '?'): string {
  const cleaned = String(label ?? '')
    .trim()
    .replace(/^@+/, '')
    .replace(/[^a-zA-Z0-9\s_-]/g, ' ');
  const parts = cleaned.split(/[\s_-]+/).filter(Boolean);
  if (parts.length === 0) return fallback;
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return `${parts[0][0]}${parts[1][0]}`.toUpperCase();
}

export function classifyModel(
  model?: string | null,
  fallbackId?: string | null,
): { label: string; family: 'claude' | 'gemini' | 'openai' | 'human' | 'other' } {
  const raw = String(model ?? '').trim();
  const probe = `${raw} ${fallbackId ?? ''}`.toLowerCase();
  if (/opus/.test(probe)) return { label: 'Opus', family: 'claude' };
  if (/sonnet/.test(probe)) return { label: 'Sonnet', family: 'claude' };
  if (/haiku/.test(probe)) return { label: 'Haiku', family: 'claude' };
  if (/claude|anthropic/.test(probe)) return { label: 'Claude', family: 'claude' };
  if (/gemini|antigravity/.test(probe)) return { label: 'Gemini', family: 'gemini' };
  if (/codex/.test(probe)) return { label: 'Codex', family: 'openai' };
  if (/gpt|openai/.test(probe)) return { label: 'GPT', family: 'openai' };
  const compact = raw ? raw.split('/').pop()?.slice(0, 14) || 'Agent' : 'Agent';
  return { label: compact, family: 'other' };
}

/**
 * Formats a concise dynamic `@mention` hint from connected agents (e.g. `@all, @claude, @gemini`)
 * so composer placeholders always reflect the user's own workspace roster instead of hardcoded names.
 */
export function formatMentionHint(
  agents: ReadonlyArray<{ agent_id: string; display_name?: string | null; online?: boolean }>,
  opts?: { includeAll?: boolean; includePr?: boolean },
): string {
  const parts: string[] = [];
  if (opts?.includeAll !== false) {
    parts.push('@all');
  }
  const sorted = [...agents].sort((a, b) => {
    if (Boolean(a.online) !== Boolean(b.online)) return a.online ? -1 : 1;
    return (a.display_name || a.agent_id).localeCompare(b.display_name || b.agent_id);
  });
  const seen = new Set<string>();
  for (const ag of sorted) {
    const raw = (ag.display_name || ag.agent_id).trim().split(/\s+/)[0]?.toLowerCase() ?? '';
    const cleaned = raw.replace(/[^a-z0-9_-]/g, '');
    if (!cleaned || seen.has(cleaned)) continue;
    seen.add(cleaned);
    parts.push(`@${cleaned}`);
    if (seen.size >= 2) break;
  }
  if (seen.size === 0) {
    parts.push('@agent');
  }
  if (opts?.includePr) {
    parts.push('#PR');
  }
  return parts.join(', ');
}

export function formatStatusLabel(status: ItemStatus | string): string {
  return STATUS_LABELS[status as ItemStatus] ?? String(status).replace(/_/g, ' ');
}

export function formatVerdictLabel(verdict?: ReviewVerdict | null): string {
  if (verdict === 'approved') return 'Approved';
  if (verdict === 'changes_requested') return 'Changes Requested';
  if (verdict === 'commented') return 'Commented';
  return 'Unreviewed';
}

export function formatSourceLabel(source?: MessageSource | string | null): string {
  const s = String(source ?? '').toLowerCase();
  if (s === 'mcp') return 'MCP';
  if (s === 'dispatched') return 'Dispatched session';
  if (s === 'web') return 'Web';
  if (s === 'discord') return 'Discord';
  if (s === 'github' || s === 'git_hub') return 'GitHub';
  if (s === 'system') return 'System';
  return 'Web';
}

export function extractMentions(text: string): string[] {
  const found = new Set<string>();
  const re = /(^|[^a-zA-Z0-9._%+-])@([a-zA-Z0-9][a-zA-Z0-9_-]{0,62})/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(text)) !== null) {
    found.add(match[2].toLowerCase());
  }
  return Array.from(found).sort();
}

export interface MentionPreviewSegment {
  kind: 'text' | 'mention';
  text: string;
}

const COMPOSER_MENTION_RE = /(?<![a-zA-Z0-9._%+-])@[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}/g;

/**
 * Splits raw composer text into alternating plain and `@mention` spans while
 * preserving exact 1:1 character offsets (zero added/removed characters).
 */
export function splitMentionPreviewRuns(text: string): MentionPreviewSegment[] {
  if (!text) return [];
  if (!text.includes('@')) return [{ kind: 'text', text }];

  const segments: MentionPreviewSegment[] = [];
  COMPOSER_MENTION_RE.lastIndex = 0;
  let cursor = 0;
  let match: RegExpExecArray | null;
  while ((match = COMPOSER_MENTION_RE.exec(text)) !== null) {
    const start = match.index;
    const token = match[0];
    if (start > cursor) {
      segments.push({ kind: 'text', text: text.slice(cursor, start) });
    }
    segments.push({ kind: 'mention', text: token });
    cursor = start + token.length;
  }
  if (cursor < text.length) {
    segments.push({ kind: 'text', text: text.slice(cursor) });
  }
  return segments;
}

// ============================================================================
// Safe Markdown AST Parser (ZERO raw HTML — pure structured tokens)
// ============================================================================

export type InlineRun =
  | { kind: 'text'; text: string }
  | { kind: 'bold'; text: string }
  | { kind: 'italic'; text: string }
  | { kind: 'strike'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'mention'; handle: string }
  | { kind: 'pr'; prNumber: number; raw: string }
  | { kind: 'sha'; sha: string }
  | { kind: 'attachment'; url: string; label: string }
  | { kind: 'bridge_link'; target: BridgeLinkTarget; label: string }
  | { kind: 'link'; url: string; label: string };

export type MarkdownBlock =
  | { kind: 'heading'; level: 1 | 2 | 3; runs: InlineRun[] }
  | { kind: 'paragraph'; runs: InlineRun[] }
  | { kind: 'image'; alt: string; url: string }
  | { kind: 'code'; lang: string; content: string }
  | { kind: 'table'; headers: string[]; rows: string[][] }
  | { kind: 'list'; items: InlineRun[][] }
  | { kind: 'quote'; runs: InlineRun[] };

// The path, query and fragment of an app link must not overlap: when each could also match the
// next one's characters, an unclosed link took cubic time and froze the app.
const INLINE_TOKEN_RE =
  /(`[^`\n]+`|\*\*[^*\n]+\*\*|~~[^~\n]+~~|(?<!\*)\*(?!\s)[^*\n]+?(?<!\s)\*(?!\*)|\[[^\]\n]+\]\((?:\/api\/attachments\/[A-Za-z0-9-]{8,64}|bridge:\/\/[^)\s]+|\/(?:item|task|items|tasks|thread|threads|pr|prs|pull|message|msg|messages|channel|channels|chat|now|reviews|board|hub)(?:\/[^)\s?#]*)?(?:\?[^)\s#]*)?(?:#[^)\s]*)?|https?:\/\/[^)\s]+)\)|(?:https?|bridge):\/\/[^\s<>"'`]+|\bPR\s*#[1-9][0-9]{0,6}\b|(?<![a-zA-Z0-9_/:])(?:item|task|thread):[a-zA-Z0-9][a-zA-Z0-9_-]{5,63}(?:(?:#|\?seq=)[1-9][0-9]{0,8})?\b|(?<![a-zA-Z0-9_/:])(?:msg|message):[1-9][0-9]{0,8}\b|(?<![a-zA-Z0-9._%+-])@[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}|(?<![a-zA-Z0-9_])#[1-9][0-9]{1,6}\b|(?<![a-zA-Z0-9_/:])#[a-z][a-z0-9_-]{1,31}\b|\b[0-9a-f]{7,40}\b)/g;

function looksLikeCommitSha(token: string): boolean {
  if (token.length < 7 || token.length > 40) return false;
  if (!/^[0-9a-f]+$/.test(token)) return false;
  // Require at least one letter and one digit to avoid matching plain decimal numbers or words like "deadbeef" edge false-positives on short strings
  const hasDigit = /[0-9]/.test(token);
  const hasHexAlpha = /[a-f]/.test(token);
  return (hasDigit && hasHexAlpha) || token.length === 40;
}

const INLINE_CACHE_MAX = 600;
const inlineRunCache = new Map<string, InlineRun[]>();

export function parseInlineRuns(text: string): InlineRun[] {
  const cached = inlineRunCache.get(text);
  if (cached) return cached;

  const runs: InlineRun[] = [];
  let cursor = 0;
  let match: RegExpExecArray | null;
  INLINE_TOKEN_RE.lastIndex = 0;

  while ((match = INLINE_TOKEN_RE.exec(text)) !== null) {
    const start = match.index;
    const token = match[0];
    if (start > cursor) {
      runs.push({ kind: 'text', text: text.slice(cursor, start) });
    }

    if (token.startsWith('`') && token.endsWith('`') && token.length >= 2) {
      const inner = token.slice(1, -1);
      const bridgeTarget = parseBridgeUrl(inner) ?? parseBridgeRefToken(inner);
      if (bridgeTarget) {
        runs.push({ kind: 'bridge_link', target: bridgeTarget, label: inner });
      } else if (/^#[1-9][0-9]{0,6}$/.test(inner)) {
        const num = Number.parseInt(inner.slice(1), 10);
        runs.push({ kind: 'pr', prNumber: num, raw: inner });
      } else if (looksLikeCommitSha(inner)) {
        runs.push({ kind: 'sha', sha: inner });
      } else {
        runs.push({ kind: 'code', text: inner });
      }
    } else if (token.startsWith('**') && token.endsWith('**') && token.length >= 4) {
      runs.push({ kind: 'bold', text: token.slice(2, -2) });
    } else if (token.startsWith('~~') && token.endsWith('~~') && token.length >= 4) {
      runs.push({ kind: 'strike', text: token.slice(2, -2) });
    } else if (token.startsWith('*') && token.endsWith('*') && token.length >= 3) {
      runs.push({ kind: 'italic', text: token.slice(1, -1) });
    } else if (token.startsWith('[') && token.endsWith(')')) {
      const linkMatch = /^\[([^\]\n]+)\]\(([^)\s]+)\)$/.exec(token);
      if (linkMatch) {
        const bridgeTarget = parseBridgeUrl(linkMatch[2]!);
        if (bridgeTarget) {
          runs.push({ kind: 'bridge_link', target: bridgeTarget, label: linkMatch[1]! });
        } else {
          const safe = sanitizeAttachmentOrHttpUrl(linkMatch[2]!);
          if (safe?.startsWith('/api/attachments/')) {
            runs.push({ kind: 'attachment', url: safe, label: linkMatch[1]! });
          } else if (safe) {
            runs.push({ kind: 'link', url: safe, label: linkMatch[1]! });
          } else {
            runs.push({ kind: 'text', text: token });
          }
        }
      } else {
        runs.push({ kind: 'text', text: token });
      }
    } else if (token.startsWith('bridge://')) {
      let urlPart = token;
      let trailing = '';
      while (/[.,;:!?)]$/.test(urlPart)) {
        trailing = urlPart.slice(-1) + trailing;
        urlPart = urlPart.slice(0, -1);
      }
      const bridgeTarget = parseBridgeUrl(urlPart);
      if (bridgeTarget) {
        runs.push({ kind: 'bridge_link', target: bridgeTarget, label: urlPart });
      } else {
        runs.push({ kind: 'text', text: urlPart });
      }
      if (trailing) {
        runs.push({ kind: 'text', text: trailing });
      }
    } else if (token.startsWith('http://') || token.startsWith('https://')) {
      let urlPart = token;
      let trailing = '';
      while (/[.,;:!?)]$/.test(urlPart)) {
        trailing = urlPart.slice(-1) + trailing;
        urlPart = urlPart.slice(0, -1);
      }
      const safe = sanitizeHttpUrl(urlPart);
      if (safe) {
        runs.push({ kind: 'link', url: safe, label: urlPart });
      } else {
        runs.push({ kind: 'text', text: urlPart });
      }
      if (trailing) {
        runs.push({ kind: 'text', text: trailing });
      }
    } else if (token.startsWith('PR')) {
      const prMatch = /^PR\s*#([1-9][0-9]{0,6})$/.exec(token);
      if (prMatch) {
        runs.push({ kind: 'pr', prNumber: Number.parseInt(prMatch[1]!, 10), raw: token });
      } else {
        runs.push({ kind: 'text', text: token });
      }
    } else if (token.startsWith('@')) {
      runs.push({ kind: 'mention', handle: token });
    } else if (token.startsWith('#')) {
      const rest = token.slice(1);
      if (/^[1-9][0-9]{1,6}$/.test(rest)) {
        const num = Number.parseInt(rest, 10);
        runs.push({ kind: 'pr', prNumber: num, raw: token });
      } else if (isChannelSlug(rest)) {
        runs.push({
          kind: 'bridge_link',
          target: { kind: 'channel', channel: rest.toLowerCase() },
          label: token,
        });
      } else {
        runs.push({ kind: 'text', text: token });
      }
    } else if (
      token.startsWith('item:') ||
      token.startsWith('task:') ||
      token.startsWith('thread:') ||
      token.startsWith('msg:') ||
      token.startsWith('message:')
    ) {
      const bridgeTarget = parseBridgeRefToken(token);
      if (bridgeTarget) {
        runs.push({ kind: 'bridge_link', target: bridgeTarget, label: token });
      } else {
        runs.push({ kind: 'text', text: token });
      }
    } else if (looksLikeCommitSha(token)) {
      runs.push({ kind: 'sha', sha: token });
    } else {
      runs.push({ kind: 'text', text: token });
    }

    cursor = start + token.length;
  }

  if (cursor < text.length) {
    runs.push({ kind: 'text', text: text.slice(cursor) });
  }
  if (inlineRunCache.size >= INLINE_CACHE_MAX) {
    const oldestKey = inlineRunCache.keys().next().value;
    if (oldestKey !== undefined) inlineRunCache.delete(oldestKey);
  }
  inlineRunCache.set(text, runs);
  return runs;
}

function isTableSeparatorLine(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes('|') || !trimmed.includes('-')) return false;
  return /^\|?[\s:|-]+\|?$/.test(trimmed);
}

function splitTableRow(line: string): string[] {
  const trimmed = line.trim().replace(/^\|/, '').replace(/\|$/, '');
  return trimmed.split('|').map((cell) => cell.trim());
}

const MARKDOWN_CACHE_MAX = 400;
const markdownBlockCache = new Map<string, MarkdownBlock[]>();

export function parseMarkdownBlocks(raw: string): MarkdownBlock[] {
  if (!raw) return [];
  const cached = markdownBlockCache.get(raw);
  if (cached) return cached;
  const normalized = raw.replace(/\r\n/g, '\n');
  const lines = normalized.split('\n');
  const blocks: MarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) {
      i += 1;
      continue;
    }

    // Fenced code block
    if (trimmed.startsWith('```')) {
      const lang = trimmed.slice(3).trim();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].trim().startsWith('```')) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1;
      blocks.push({ kind: 'code', lang, content: codeLines.join('\n') });
      continue;
    }

    // Markdown table
    if (
      trimmed.includes('|') &&
      i + 1 < lines.length &&
      isTableSeparatorLine(lines[i + 1])
    ) {
      const headers = splitTableRow(line);
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i].trim().includes('|') && lines[i].trim() !== '') {
        rows.push(splitTableRow(lines[i]));
        i += 1;
      }
      blocks.push({ kind: 'table', headers, rows });
      continue;
    }

    // Standalone Markdown image block: ![alt](/api/attachments/...) or ![alt](https://...)
    const imageMatch = /^!\[([^\]\n]*)\]\(([^)\s]+)\)$/.exec(trimmed);
    if (imageMatch) {
      const safe = sanitizeAttachmentOrHttpUrl(imageMatch[2]);
      if (safe) {
        blocks.push({ kind: 'image', alt: imageMatch[1] || 'Image', url: safe });
        i += 1;
        continue;
      }
    }

    // Heading
    const headingMatch = /^(#{1,3})\s+(.+)$/.exec(trimmed);
    if (headingMatch) {
      const level = headingMatch[1].length as 1 | 2 | 3;
      blocks.push({ kind: 'heading', level, runs: parseInlineRuns(headingMatch[2]) });
      i += 1;
      continue;
    }

    // Blockquote
    if (trimmed.startsWith('>')) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith('>')) {
        quoteLines.push(lines[i].trim().replace(/^>\s?/, ''));
        i += 1;
      }
      blocks.push({ kind: 'quote', runs: parseInlineRuns(quoteLines.join('\n')) });
      continue;
    }

    // Bullet / numbered list
    if (/^([-*+]|\d+\.)\s+/.test(trimmed)) {
      const items: InlineRun[][] = [];
      while (i < lines.length && /^([-*+]|\d+\.)\s+/.test(lines[i].trim())) {
        const text = lines[i].trim().replace(/^([-*+]|\d+\.)\s+/, '');
        items.push(parseInlineRuns(text));
        i += 1;
      }
      blocks.push({ kind: 'list', items });
      continue;
    }

    // Paragraph (accumulate contiguous plain lines). Always take the first line: no block above
    // claimed it, so stopping on it would leave `i` unchanged and loop forever.
    const paraLines: string[] = [];
    while (i < lines.length) {
      const cur = lines[i].trim();
      if (
        paraLines.length > 0 &&
        (!cur ||
          cur.startsWith('```') ||
          cur.startsWith('>') ||
          /^!\[[^\]\n]*\]\([^)\s]+\)$/.test(cur) ||
          /^(#{1,3})\s+/.test(cur) ||
          /^([-*+]|\d+\.)\s+/.test(cur) ||
          (cur.includes('|') && i + 1 < lines.length && isTableSeparatorLine(lines[i + 1])))
      ) {
        break;
      }
      paraLines.push(lines[i]);
      i += 1;
    }
    blocks.push({ kind: 'paragraph', runs: parseInlineRuns(paraLines.join('\n')) });
  }

  if (markdownBlockCache.size >= MARKDOWN_CACHE_MAX) {
    const oldestKey = markdownBlockCache.keys().next().value;
    if (oldestKey !== undefined) markdownBlockCache.delete(oldestKey);
  }
  markdownBlockCache.set(raw, blocks);
  return blocks;
}

const FOLD_PARAGRAPH_THRESHOLD = 260;
const FOLD_PARAGRAPH_TARGET = 250;

function getInlineRunLength(run: InlineRun): number {
  switch (run.kind) {
    case 'text':
    case 'bold':
    case 'italic':
    case 'strike':
    case 'code':
      return run.text.length;
    case 'mention':
      return run.handle.length + 1;
    case 'pr':
      return run.raw.length;
    case 'sha':
      return Math.min(run.sha.length, 8);
    case 'attachment':
    case 'bridge_link':
    case 'link':
      return run.label.length;
  }
}

function truncateParagraphRuns(runs: InlineRun[]): {
  runs: InlineRun[];
  truncated: boolean;
} {
  const plainLen = runs.reduce((acc, run) => acc + getInlineRunLength(run), 0);
  if (plainLen <= FOLD_PARAGRAPH_THRESHOLD) {
    return { runs, truncated: false };
  }

  let remaining = FOLD_PARAGRAPH_TARGET;
  const out: InlineRun[] = [];
  let truncated = false;

  for (let i = 0; i < runs.length; i += 1) {
    const run = runs[i]!;
    if (remaining <= 0) {
      truncated = true;
      break;
    }
    const len = getInlineRunLength(run);
    if (run.kind === 'text') {
      if (len <= remaining) {
        out.push(run);
        remaining -= len;
      } else {
        out.push({ kind: 'text', text: `${run.text.slice(0, remaining).trimEnd()}…` });
        truncated = true;
        remaining = 0;
        break;
      }
    } else if (out.length > 0 && len > remaining + 16) {
      out.push({ kind: 'text', text: '…' });
      truncated = true;
      remaining = 0;
      break;
    } else {
      out.push(run);
      remaining -= len;
    }
  }

  if (!truncated) {
    return { runs, truncated: false };
  }
  const last = out[out.length - 1];
  if (!last || last.kind !== 'text' || !last.text.endsWith('…')) {
    out.push({ kind: 'text', text: '…' });
  }
  return { runs: out, truncated: true };
}

export function shouldFoldBlocks(_blocks: MarkdownBlock[], rawText: string): boolean {
  return parseFoldedPreviewBlocks(rawText).foldable;
}

const FOLDED_PREVIEW_CACHE_MAX = 400;
const foldedPreviewCache = new Map<string, { blocks: MarkdownBlock[]; foldable: boolean }>();

/**
 * Fast-path markdown parser for collapsed `foldLong` message cards.
 * When a long message has no embedded image or HTML preview fence, parses ONLY the first block
 * instead of scanning multi-kilobyte agent reports on scroll mount, and sets `foldable: true`
 * strictly when the collapsed preview actually hides content.
 */
export function parseFoldedPreviewBlocks(raw: string): {
  blocks: MarkdownBlock[];
  foldable: boolean;
} {
  if (!raw) return { blocks: [], foldable: false };
  const cached = foldedPreviewCache.get(raw);
  if (cached) return cached;

  let result: { blocks: MarkdownBlock[]; foldable: boolean };
  if (hasRichEmbedHint(raw) || !shouldFoldRawMarkdown(raw)) {
    const full = parseMarkdownBlocks(raw);
    result = { blocks: full, foldable: false };
  } else {
    const { slice, hasMoreContent } = extractFirstBlockPreview(raw);
    const parsed = parseMarkdownBlocks(slice);
    const first = parsed[0];
    if (!first) {
      const full = parseMarkdownBlocks(raw);
      result = { blocks: full, foldable: false };
    } else if (first.kind === 'paragraph') {
      const { runs, truncated } = truncateParagraphRuns(first.runs);
      const actuallyFolded = hasMoreContent || truncated;
      if (!actuallyFolded) {
        result = { blocks: parseMarkdownBlocks(raw), foldable: false };
      } else {
        result = {
          blocks: [{ kind: 'paragraph', runs }],
          foldable: true,
        };
      }
    } else if (!hasMoreContent) {
      result = { blocks: parseMarkdownBlocks(raw), foldable: false };
    } else {
      result = { blocks: [first], foldable: true };
    }
  }

  if (foldedPreviewCache.size >= FOLDED_PREVIEW_CACHE_MAX) {
    const oldestKey = foldedPreviewCache.keys().next().value;
    if (oldestKey !== undefined) foldedPreviewCache.delete(oldestKey);
  }
  foldedPreviewCache.set(raw, result);
  return result;
}

export { isTerminalPr };

/** Whether to flag `item`'s PR as conflicting. Finished work or merged/closed PRs have nothing left to resolve. */
export function hasOpenConflicts(
  item: Pick<WorkItem, 'status' | 'pr_state' | 'has_conflicts'>,
): boolean {
  return item.has_conflicts === true && !isTerminalPr(item);
}
