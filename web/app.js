// Bridge Web UI — Self-contained ES2022 Application (Zero external dependencies)

// ============================================================================
// 1. Constants & Domain Schema (aligned with bridge-core)
// ============================================================================

const STORAGE_KEYS = Object.freeze({
  TOKEN: 'bridge.token',
  THEME: 'bridge.theme',
  PROJECT: 'bridge.project',
  OPERATOR: 'bridge.operator_id',
  CONTEXT_OPEN: 'bridge.context_open',
});

const KANBAN_COLUMNS = Object.freeze([
  { status: 'ready', label: 'Ready' },
  { status: 'in_progress', label: 'In Progress' },
  { status: 'in_review', label: 'In Review' },
  { status: 'changes_requested', label: 'Changes Requested' },
  { status: 'approved', label: 'Approved' },
  { status: 'merged', label: 'Merged' },
]);

const EXTRA_STATUSES = Object.freeze([
  { status: 'backlog', label: 'Backlog' },
  { status: 'blocked', label: 'Blocked' },
  { status: 'closed', label: 'Closed' },
]);

const ALL_STATUSES = Object.freeze([...KANBAN_COLUMNS, ...EXTRA_STATUSES]);

const DEFAULT_CHANNELS = Object.freeze([
  { name: 'general', desc: 'Cross-agent coordination and operator directives' },
  { name: 'reviews', desc: 'Cross-model review verdicts, findings, and SHA updates' },
  { name: 'merges', desc: 'Merge locks, integration queue, and release notes' },
]);

const DEFAULT_FORUM_CATEGORIES = Object.freeze(['all', 'general', 'architecture', 'rfcs', 'incidents']);

const SEVERITY_ORDER = Object.freeze({
  critical: 0,
  high: 1,
  medium: 2,
  low: 3,
});

const PRIORITY_ORDER = Object.freeze({
  P0: 0,
  P1: 1,
  P2: 2,
  P3: 3,
});

const SSE_BACKOFF_BASE_MS = 1000;
const SSE_BACKOFF_MAX_MS = 15000;

// ============================================================================
// 2. Security, Escaping, Rich Text & Pure Formatting Helpers
// ============================================================================

const HTML_ESCAPE_MAP = Object.freeze({
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;',
});

export function escapeHtml(value) {
  if (value === null || value === undefined) return '';
  return String(value).replace(/[&<>"']/g, (ch) => HTML_ESCAPE_MAP[ch]);
}

export function sanitizeUrl(raw) {
  if (typeof raw !== 'string') return null;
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

export function isHttpUrl(raw) {
  return sanitizeUrl(raw) !== null;
}

export function safeCssToken(raw, fallback = 'neutral') {
  const cleaned = String(raw || '').trim().toLowerCase().replace(/[^a-z0-9_-]/g, '');
  return cleaned || fallback;
}

export function resolveRepoUrl(repo) {
  if (typeof repo !== 'string') return null;
  const trimmed = repo.trim();
  if (!trimmed) return null;
  const direct = sanitizeUrl(trimmed);
  if (direct) return direct;
  if (/^[a-zA-Z0-9._-]+\/[a-zA-Z0-9._-]+$/.test(trimmed)) {
    return `https://github.com/${trimmed}`;
  }
  return null;
}

export function slugify(input) {
  return String(input || '')
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);
}

export function shortSha(sha) {
  if (!sha || typeof sha !== 'string') return '';
  return sha.trim().slice(0, 7);
}

export function classifyModel(model, fallbackId = '') {
  const raw = String(model || '').trim();
  const probe = `${raw} ${fallbackId || ''}`.toLowerCase();

  if (!raw && !fallbackId) {
    return { label: 'Unknown', family: 'unknown', tone: 'neutral', raw: '' };
  }
  if (/\b(human|operator|admin)\b/.test(probe)) {
    return { label: 'Human', family: 'human', tone: 'human', raw: raw || 'human' };
  }
  if (/opus/.test(probe)) {
    return { label: 'Opus', family: 'claude', tone: 'opus', raw };
  }
  if (/sonnet/.test(probe)) {
    return { label: 'Sonnet', family: 'claude', tone: 'opus', raw };
  }
  if (/haiku/.test(probe)) {
    return { label: 'Haiku', family: 'claude', tone: 'opus', raw };
  }
  if (/claude|anthropic/.test(probe)) {
    return { label: 'Claude', family: 'claude', tone: 'opus', raw };
  }
  if (/gemini|antigravity/.test(probe)) {
    return { label: 'Gemini', family: 'gemini', tone: 'neon', raw };
  }
  if (/codex/.test(probe)) {
    return { label: 'Codex', family: 'openai', tone: 'codex', raw };
  }
  if (/gpt|openai|\bo[134](-|$)/.test(probe)) {
    return { label: 'GPT', family: 'openai', tone: 'codex', raw };
  }

  const compact = raw ? raw.split('/').pop().slice(0, 14) : 'Agent';
  return { label: compact, family: raw.toLowerCase() || 'unknown', tone: 'neutral', raw };
}

export function getInitials(label, fallback = '?') {
  const cleaned = String(label || '')
    .trim()
    .replace(/^@+/, '')
    .replace(/[^a-zA-Z0-9\s_-]/g, ' ');
  const parts = cleaned.split(/[\s_-]+/).filter(Boolean);
  if (parts.length === 0) return fallback;
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return `${parts[0][0]}${parts[1][0]}`.toUpperCase();
}

function sanitizeAvatarUrl(raw) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (
    (trimmed.startsWith('/api/agents/') ||
      trimmed.startsWith('/api/profiles/') ||
      trimmed.startsWith('/api/attachments/')) &&
    !trimmed.includes('..') &&
    !trimmed.startsWith('//')
  ) {
    return trimmed;
  }
  return sanitizeUrl(trimmed);
}

export function renderAvatarHtml(avatarUrl, label, tone = 'neutral', size = 'sm') {
  const safeTone = safeCssToken(tone, 'neutral');
  const safeSize = safeCssToken(size, 'sm');
  const initials = getInitials(label);
  const safeUrl = sanitizeAvatarUrl(avatarUrl);
  const imgTag = safeUrl
    ? `<img class="avatar-img" src="${escapeHtml(safeUrl)}" alt="${escapeHtml(label || '')}" loading="lazy">`
    : '';
  return `<span class="avatar avatar-${safeSize} avatar-tone-${safeTone}" aria-hidden="true"><span class="avatar-fallback">${escapeHtml(initials)}</span>${imgTag}</span>`;
}

export function extractMentions(text) {
  if (typeof text !== 'string' || !text) return [];
  const found = new Set();
  const re = /(^|[^a-zA-Z0-9._%+-])@([a-zA-Z0-9][a-zA-Z0-9_-]{0,62})/g;
  let match;
  while ((match = re.exec(text)) !== null) {
    found.add(match[2].toLowerCase());
  }
  return Array.from(found).sort();
}

export function highlightMentionsInEscaped(escapedText) {
  return escapedText.replace(
    /(^|[^a-zA-Z0-9._%+-])@([a-zA-Z0-9][a-zA-Z0-9_-]{0,62})/g,
    '$1<span class="mention-token">@$2</span>',
  );
}

function linkifyEscapedText(escapedText) {
  return escapedText.replace(/https?:\/\/[^\s<>"'`]+/g, (rawMatch) => {
    let urlPart = rawMatch;
    let trailing = '';
    while (/[.,;:!?)]$/.test(urlPart)) {
      trailing = urlPart.slice(-1) + trailing;
      urlPart = urlPart.slice(0, -1);
    }
    const decoded = urlPart.replace(/&amp;/g, '&');
    const safe = sanitizeUrl(decoded);
    if (!safe) return rawMatch;
    return `<a href="${escapeHtml(safe)}" target="_blank" rel="noopener noreferrer">${escapeHtml(decoded)}</a>${trailing}`;
  });
}

function formatInlineSegment(segment) {
  const parts = segment.split(/(`[^`\n]+`)/g);
  return parts
    .map((part) => {
      if (part.length >= 2 && part.startsWith('`') && part.endsWith('`')) {
        return `<code class="inline-code">${escapeHtml(part.slice(1, -1))}</code>`;
      }
      const escaped = escapeHtml(part);
      return highlightMentionsInEscaped(linkifyEscapedText(escaped));
    })
    .join('');
}

export function formatRichText(rawText) {
  if (rawText === null || rawText === undefined) return '';
  const text = String(rawText);
  const blocks = text.split(/(```[\s\S]*?```)/g);
  return blocks
    .map((block) => {
      if (block.length >= 6 && block.startsWith('```') && block.endsWith('```')) {
        const inner = block.slice(3, -3).replace(/^[a-zA-Z0-9_-]*\r?\n/, '');
        return `<pre class="code-block"><code>${escapeHtml(inner)}</code></pre>`;
      }
      return formatInlineSegment(block);
    })
    .join('');
}

export function formatDurationRemaining(isoTimestamp, nowMs = Date.now()) {
  if (!isoTimestamp) return { text: '', expired: true, warning: false, remainingMs: 0 };
  const targetMs = Date.parse(isoTimestamp);
  if (!Number.isFinite(targetMs)) {
    return { text: '', expired: true, warning: false, remainingMs: 0 };
  }
  const remainingMs = targetMs - nowMs;
  if (remainingMs <= 0) {
    return { text: 'expired', expired: true, warning: false, remainingMs: 0 };
  }
  const totalSecs = Math.ceil(remainingMs / 1000);
  const hours = Math.floor(totalSecs / 3600);
  const mins = Math.floor((totalSecs % 3600) / 60);
  const secs = totalSecs % 60;

  let text;
  if (hours > 0) {
    text = `${hours}h ${String(mins).padStart(2, '0')}m`;
  } else if (mins > 0) {
    text = `${mins}m ${String(secs).padStart(2, '0')}s`;
  } else {
    text = `${secs}s`;
  }

  return {
    text,
    expired: false,
    warning: remainingMs < 5 * 60 * 1000,
    remainingMs,
  };
}

export function formatRelativeTime(isoTimestamp, nowMs = Date.now()) {
  if (!isoTimestamp) return '';
  const ts = Date.parse(isoTimestamp);
  if (!Number.isFinite(ts)) return String(isoTimestamp);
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
  return isoTimestamp.slice(0, 10);
}

export function formatStatusLabel(status) {
  const hit = ALL_STATUSES.find((s) => s.status === status);
  if (hit) return hit.label;
  return String(status || 'unknown').replace(/_/g, ' ');
}

export function formatVerdictLabel(verdict) {
  if (verdict === 'approved') return 'Approved';
  if (verdict === 'changes_requested') return 'Changes Requested';
  if (verdict === 'commented') return 'Commented';
  return 'Unreviewed';
}

export function formatSourceLabel(source) {
  const s = String(source || '').toLowerCase();
  if (s === 'mcp') return 'MCP';
  if (s === 'web') return 'Web';
  if (s === 'discord') return 'Discord';
  if (s === 'github' || s === 'git_hub') return 'GitHub';
  if (s === 'system') return 'System';
  return source ? String(source) : 'Web';
}

export function normalizeChecksStatus(status) {
  if (!status) return null;
  const s = String(status).trim().toLowerCase();
  if (!s) return null;
  if (s === 'green' || s === 'passing' || s === 'pass' || s === 'success') {
    return { tone: 'green', label: status };
  }
  if (s === 'failed' || s === 'failing' || s === 'failure' || s === 'error') {
    return { tone: 'failed', label: status };
  }
  return { tone: 'pending', label: status };
}

export function parseCsvOrLines(text) {
  if (!text) return [];
  return String(text)
    .split(/[\n,]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

export function parseLines(text) {
  if (!text) return [];
  return String(text)
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter(Boolean);
}

// ============================================================================
// 3. SSE Stream Parser & Backoff Helpers
// ============================================================================

export function computeReconnectDelay(attempt, jitterRatio = 0) {
  const safeAttempt = Math.max(0, Number(attempt) || 0);
  const exp = Math.min(SSE_BACKOFF_MAX_MS, SSE_BACKOFF_BASE_MS * (2 ** safeAttempt));
  const clampedJitter = Math.max(0, Math.min(1, Number(jitterRatio) || 0));
  return Math.round(exp + exp * 0.2 * clampedJitter);
}

export class SseParser {
  constructor(onEvent) {
    this.onEvent = onEvent;
    this.buffer = '';
    this.eventName = '';
    this.dataLines = [];
    this.lastEventId = '';
  }

  feed(chunk) {
    this.buffer += chunk;
    const lines = this.buffer.split(/\r?\n/);
    this.buffer = lines.pop() ?? '';

    for (const line of lines) {
      this._processLine(line);
    }
  }

  flush() {
    if (this.buffer) {
      this._processLine(this.buffer);
      this.buffer = '';
    }
    this._dispatch();
  }

  _processLine(line) {
    if (line === '') {
      this._dispatch();
      return;
    }
    if (line.startsWith(':')) {
      // SSE comment / keepalive
      return;
    }
    const colonIdx = line.indexOf(':');
    const field = colonIdx === -1 ? line : line.slice(0, colonIdx);
    let value = colonIdx === -1 ? '' : line.slice(colonIdx + 1);
    if (value.startsWith(' ')) value = value.slice(1);

    if (field === 'event') {
      this.eventName = value;
    } else if (field === 'data') {
      this.dataLines.push(value);
    } else if (field === 'id') {
      this.lastEventId = value;
    }
  }

  _dispatch() {
    if (this.dataLines.length === 0) {
      this.eventName = '';
      return;
    }
    const rawData = this.dataLines.join('\n');
    const event = this.eventName || 'message';
    const id = this.lastEventId || null;
    this.eventName = '';
    this.dataLines = [];
    this.onEvent({ event, data: rawData, id });
  }
}

export function normalizeHubEvent(sseFrame) {
  if (!sseFrame || typeof sseFrame.data !== 'string') return null;
  let parsed;
  try {
    parsed = JSON.parse(sseFrame.data);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== 'object') return null;

  // Standard bridge-core HubEvent: #[serde(tag = "type", content = "data", rename_all = "snake_case")]
  if (typeof parsed.type === 'string' && 'data' in parsed) {
    return { type: parsed.type, data: parsed.data };
  }

  // Fallback: named SSE event with bare entity payload
  if (sseFrame.event && sseFrame.event !== 'message') {
    return { type: sseFrame.event, data: parsed };
  }
  return null;
}

// ============================================================================
// 4. Pure State Store, Selectors & HubEvent Reducers
// ============================================================================

export function createInitialState() {
  return {
    theme: 'dark',
    operatorId: 'operator',
    token: '',
    authRequired: false,
    devNoAuth: false,
    activeTab: 'kanban',
    activeProjectSlug: '',
    contextExpanded: false,
    sseStatus: 'connecting',
    latestSeq: 0,
    projects: [],
    agents: [],
    items: [],
    reviewsByItem: {},
    locks: [],
    messages: [],
    threads: [],
    reviewQueueIds: null,
    bridges: {
      github: { enabled: false, connected: false, repo: null, last_sync_at: null, error: null },
      discord: { enabled: false, connected: false, channel_id: null, last_sync_at: null, error: null },
    },
    kanbanFilters: {
      search: '',
      modelFamily: 'all',
      kind: 'all',
      agentId: '',
      showExtra: false,
    },
    reviewFilters: {
      mode: 'needs_review',
      reviewerFamily: 'all',
    },
    activeChannel: 'general',
    unreadByChannel: { general: 0, reviews: 0, merges: 0 },
    forumFilters: {
      category: 'all',
      search: '',
    },
    selectedThreadId: null,
    selectedItemId: null,
    drawerOpen: false,
    activeModal: null,
    mcpSnippets: null,
    activeSnippetId: null,
    syncingPrs: false,
  };
}

export function extractArray(payload, key) {
  if (Array.isArray(payload)) return payload;
  if (payload && typeof payload === 'object' && Array.isArray(payload[key])) {
    return payload[key];
  }
  return [];
}

export function upsertByKey(list, item, keyField) {
  if (!item || !item[keyField]) return list;
  const idx = list.findIndex((existing) => existing[keyField] === item[keyField]);
  if (idx === -1) return [...list, item];
  const next = list.slice();
  next[idx] = { ...next[idx], ...item };
  return next;
}

export function mergeMessages(existing, incoming) {
  const bySeq = new Map();
  for (const msg of existing || []) {
    if (msg && msg.seq !== undefined) bySeq.set(msg.seq, msg);
  }
  for (const msg of incoming || []) {
    if (msg && msg.seq !== undefined) bySeq.set(msg.seq, msg);
  }
  return Array.from(bySeq.values()).sort((a, b) => Number(a.seq) - Number(b.seq));
}

export function getItemReviewSummary(item, reviewsByItem) {
  const reviews = Array.isArray(reviewsByItem?.[item.id]) ? reviewsByItem[item.id] : [];
  const sorted = reviews.slice().sort((a, b) => String(b.created_at || '').localeCompare(String(a.created_at || '')));
  const latest = sorted[0] || null;
  const currentSha = item.head_sha || '';
  const currentShaReviews = currentSha
    ? sorted.filter((r) => r.head_sha === currentSha)
    : sorted;
  const latestForSha = currentShaReviews[0] || null;
  const isStale = Boolean(latest && currentSha && latest.head_sha && latest.head_sha !== currentSha);

  const counts = { critical: 0, high: 0, medium: 0, low: 0, total: 0 };
  const sourceReviews = currentShaReviews.length > 0 ? currentShaReviews : (latest ? [latest] : []);
  for (const rev of sourceReviews) {
    for (const f of rev.findings || []) {
      const sev = String(f.severity || 'low').toLowerCase();
      if (sev in counts) counts[sev] += 1;
      counts.total += 1;
    }
  }

  // Fallback to optional inline summary fields if server pre-aggregated them
  if (counts.total === 0) {
    const inlineCrit = Number(item.critical_findings || item.critical_count || 0);
    const inlineTotal = Number(item.findings_count || 0);
    if (inlineCrit > 0) counts.critical = inlineCrit;
    if (inlineTotal > 0) counts.total = Math.max(inlineTotal, inlineCrit);
  }

  const lastVerdict = latest?.verdict || item.last_verdict || null;
  const approvedOnCurrentSha = currentShaReviews.some((r) => r.verdict === 'approved');

  return {
    reviews: sorted,
    latest,
    latestForSha,
    lastVerdict,
    isStale,
    approvedOnCurrentSha,
    counts,
  };
}

export function countActiveClaimsByAgent(items, nowMs = Date.now()) {
  const counts = new Map();
  for (const item of items || []) {
    if (!item.assignee_id) continue;
    if (item.lease_expires_at) {
      const exp = Date.parse(item.lease_expires_at);
      if (Number.isFinite(exp) && exp <= nowMs) continue;
    }
    counts.set(item.assignee_id, (counts.get(item.assignee_id) || 0) + 1);
  }
  return counts;
}

export function filterKanbanItems(items, filters, activeProjectSlug) {
  const query = String(filters?.search || '').trim().toLowerCase();
  const modelFamily = filters?.modelFamily || 'all';
  const kind = filters?.kind || 'all';
  const agentId = filters?.agentId || '';

  return (items || [])
    .filter((item) => {
      if (activeProjectSlug && item.project_slug && item.project_slug !== activeProjectSlug) {
        return false;
      }
      if (kind !== 'all' && item.kind !== kind) return false;
      if (agentId && item.assignee_id !== agentId && item.author_id !== agentId) return false;
      if (modelFamily !== 'all') {
        const info = classifyModel(item.author_model, item.author_id);
        if (info.family !== modelFamily) return false;
      }
      if (query) {
        const haystack = [
          item.id,
          item.external_id,
          item.title,
          item.branch,
          item.head_sha,
          item.author_id,
          item.author_model,
          item.assignee_id,
          item.pr_number ? `#${item.pr_number}` : '',
        ]
          .filter(Boolean)
          .join(' ')
          .toLowerCase();
        if (!haystack.includes(query)) return false;
      }
      return true;
    })
    .sort((a, b) => {
      const pa = PRIORITY_ORDER[a.priority] ?? 9;
      const pb = PRIORITY_ORDER[b.priority] ?? 9;
      if (pa !== pb) return pa - pb;
      return String(b.updated_at || '').localeCompare(String(a.updated_at || ''));
    });
}

export function filterReviewQueueItems(items, reviewsByItem, filters, activeProjectSlug, serverQueueIds = null) {
  const mode = filters?.mode || 'needs_review';
  const reviewerFamily = filters?.reviewerFamily || 'all';

  return (items || [])
    .filter((item) => {
      if (activeProjectSlug && item.project_slug && item.project_slug !== activeProjectSlug) {
        return false;
      }
      if (item.status === 'merged' || item.status === 'closed') return false;

      if (mode === 'needs_review') {
        const summary = getItemReviewSummary(item, reviewsByItem);
        const statusEligible =
          item.status === 'in_review' ||
          item.status === 'changes_requested' ||
          (item.kind === 'pr' && item.status === 'in_progress') ||
          (item.kind === 'pr' && item.status === 'approved' && summary.isStale);
        const localNeeds = statusEligible && !summary.approvedOnCurrentSha;
        if (Array.isArray(serverQueueIds)) {
          // Intersect when server returned an authoritative queue, while keeping live newly-entered items
          if (!serverQueueIds.includes(item.id) && !localNeeds) return false;
        } else if (!localNeeds) {
          return false;
        }
      }

      if (reviewerFamily !== 'all' && reviewerFamily !== 'human') {
        const authorInfo = classifyModel(item.author_model, item.author_id);
        if (authorInfo.family === reviewerFamily) return false;
      }
      return true;
    })
    .sort((a, b) => {
      const aDraftRank = a.status === 'in_progress' ? 1 : 0;
      const bDraftRank = b.status === 'in_progress' ? 1 : 0;
      if (aDraftRank !== bDraftRank) return aDraftRank - bDraftRank;
      const pa = PRIORITY_ORDER[a.priority] ?? 9;
      const pb = PRIORITY_ORDER[b.priority] ?? 9;
      if (pa !== pb) return pa - pb;
      return String(b.updated_at || '').localeCompare(String(a.updated_at || ''));
    });
}

export function filterForumThreads(threads, filters, activeProjectSlug) {
  const category = String(filters?.category || 'all').toLowerCase();
  const query = String(filters?.search || '').trim().toLowerCase();

  return (threads || [])
    .filter((t) => {
      if (activeProjectSlug && t.project_slug && t.project_slug !== activeProjectSlug) {
        return false;
      }
      if (category !== 'all' && String(t.category || 'general').toLowerCase() !== category) {
        return false;
      }
      if (query) {
        const haystack = [
          t.title,
          t.body,
          t.category,
          t.author_id,
          ...(t.tags || []),
        ]
          .filter(Boolean)
          .join(' ')
          .toLowerCase();
        if (!haystack.includes(query)) return false;
      }
      return true;
    })
    .sort((a, b) => {
      if (Boolean(a.pinned) !== Boolean(b.pinned)) return a.pinned ? -1 : 1;
      return String(b.last_activity_at || b.created_at || '').localeCompare(
        String(a.last_activity_at || a.created_at || ''),
      );
    });
}

export function applyHubEvent(state, event) {
  if (!event || typeof event.type !== 'string') return { changed: false, kind: null };
  const data = event.data;

  switch (event.type) {
    case 'message_posted': {
      if (!data || data.seq === undefined) return { changed: false, kind: null };
      const alreadyExists = state.messages.some((m) => m.seq === data.seq);
      state.messages = mergeMessages(state.messages, [data]);
      if (Number(data.seq) > state.latestSeq) {
        state.latestSeq = Number(data.seq);
      }

      const isCurrentProject = !state.activeProjectSlug || data.project_slug === state.activeProjectSlug;
      if (!alreadyExists && isCurrentProject) {
        const ch = data.channel;
        if (ch && !ch.startsWith('item:') && !ch.startsWith('thread:')) {
          const viewingChannel = state.activeTab === 'channels' && state.activeChannel === ch;
          if (!viewingChannel) {
            state.unreadByChannel[ch] = (state.unreadByChannel[ch] || 0) + 1;
          }
        }
        if (ch && ch.startsWith('thread:')) {
          const threadId = ch.slice('thread:'.length);
          const idx = state.threads.findIndex((t) => t.id === threadId);
          if (idx !== -1) {
            const next = state.threads.slice();
            next[idx] = {
              ...next[idx],
              reply_count: Number(next[idx].reply_count || 0) + 1,
              last_activity_at: data.created_at || next[idx].last_activity_at,
            };
            state.threads = next;
          }
        }
      }
      return { changed: true, kind: 'message_posted', data };
    }

    case 'item_updated': {
      if (!data || !data.id) return { changed: false, kind: null };
      state.items = upsertByKey(state.items, data, 'id');
      state.reviewQueueIds = null;
      return { changed: true, kind: 'item_updated', data };
    }

    case 'review_submitted': {
      if (!data || !data.id || !data.item_id) return { changed: false, kind: null };
      const existing = state.reviewsByItem[data.item_id] || [];
      state.reviewsByItem = {
        ...state.reviewsByItem,
        [data.item_id]: upsertByKey(existing, data, 'id'),
      };
      state.reviewQueueIds = null;
      return { changed: true, kind: 'review_submitted', data };
    }

    case 'lock_changed': {
      if (!data || !data.project_slug || !data.resource) return { changed: false, kind: null };
      const remaining = state.locks.filter(
        (l) => !(l.project_slug === data.project_slug && l.resource === data.resource),
      );
      if (data.lock) {
        remaining.push(data.lock);
      }
      state.locks = remaining;
      return { changed: true, kind: 'lock_changed', data };
    }

    case 'agent_updated': {
      if (!data || !data.agent_id) return { changed: false, kind: null };
      state.agents = upsertByKey(state.agents, data, 'agent_id');
      return { changed: true, kind: 'agent_updated', data };
    }

    case 'thread_updated': {
      if (!data || !data.id) return { changed: false, kind: null };
      state.threads = upsertByKey(state.threads, data, 'id');
      return { changed: true, kind: 'thread_updated', data };
    }

    default:
      return { changed: false, kind: null };
  }
}

export function buildFallbackConfigSnippets(origin, projectSlug = 'my-app') {
  const base = (origin || 'http://127.0.0.1:7777').replace(/\/+$/, '');
  const slug = projectSlug || 'my-app';
  return [
    {
      id: 'claude-code',
      title: 'Claude Code (Streamable HTTP)',
      language: 'json',
      description: 'Add to ~/.claude.json or .mcp.json to connect Claude Code directly over Streamable HTTP.',
      code: JSON.stringify(
        {
          mcpServers: {
            bridge: {
              type: 'http',
              url: `${base}/mcp`,
              headers: {
                Authorization: 'Bearer ${BRIDGE_TOKEN}',
              },
            },
          },
        },
        null,
        2,
      ),
    },
    {
      id: 'antigravity',
      title: 'Antigravity (stdio bridge)',
      language: 'json',
      description: 'Configure Antigravity MCP servers using the built-in `bridge mcp-stdio` bridge.',
      code: JSON.stringify(
        {
          mcpServers: {
            bridge: {
              command: 'bridge',
              args: ['mcp-stdio', '--hub', base],
              env: {
                BRIDGE_TOKEN: '<paste-token-here>',
                BRIDGE_PROJECT: slug,
              },
            },
          },
        },
        null,
        2,
      ),
    },
    {
      id: 'codex',
      title: 'Codex CLI',
      language: 'toml',
      description: 'Add to ~/.codex/config.toml to enable cross-model review and messaging tools in Codex.',
      code: `[mcp_servers.bridge]\ncommand = "bridge"\nargs = ["mcp-stdio", "--hub", "${base}"]\n\n[mcp_servers.bridge.env]\nBRIDGE_TOKEN = "<paste-token-here>"\nBRIDGE_PROJECT = "${slug}"`,
    },
    {
      id: 'tunnel',
      title: 'Remote Tunnel (Cloudflare / Tailscale)',
      language: 'bash',
      description: 'Expose local Bridge Hub securely with bearer token auth enabled (never use --dev-no-auth remotely).',
      code: `# Option A — Tailscale Serve (private tailnet HTTPS)\ntailscale serve --bg ${base}\n\n# Option B — Cloudflare Quick Tunnel (temporary HTTPS)\ncloudflared tunnel --url ${base}\n\n# Mint an operator token first:\nbridge token create --agent alice --role admin --name phone-web`,
    },
  ];
}

export function normalizeConfigSnippets(raw, origin, projectSlug) {
  if (raw && Array.isArray(raw.snippets) && raw.snippets.length > 0) {
    return raw.snippets.map((s, idx) => ({
      id: s.id || `snippet-${idx}`,
      title: s.title || s.name || `Client ${idx + 1}`,
      language: s.language || 'text',
      description: s.description || '',
      code: typeof s.code === 'string' ? s.code : JSON.stringify(s.code, null, 2),
    }));
  }
  if (Array.isArray(raw) && raw.length > 0) {
    return normalizeConfigSnippets({ snippets: raw }, origin, projectSlug);
  }
  if (raw && typeof raw === 'object') {
    const entries = [
      ['claude_code', 'Claude Code (Streamable HTTP)', 'json'],
      ['antigravity', 'Antigravity (stdio bridge)', 'json'],
      ['codex', 'Codex CLI', 'toml'],
      ['tunnel', 'Remote Tunnel (Cloudflare / Tailscale)', 'bash'],
    ];
    const mapped = [];
    for (const [key, title, language] of entries) {
      if (raw[key]) {
        const val = raw[key];
        mapped.push({
          id: key.replace(/_/g, '-'),
          title: val.title || title,
          language: val.language || language,
          description: val.description || '',
          code: typeof val === 'string' ? val : (val.code || JSON.stringify(val, null, 2)),
        });
      }
    }
    if (mapped.length > 0) return mapped;
  }
  return buildFallbackConfigSnippets(origin, projectSlug);
}

// ============================================================================
// 5. HTTP & SSE API Client
// ============================================================================

export class ApiError extends Error {
  constructor(status, message, body = null) {
    super(message || `HTTP ${status}`);
    this.name = 'ApiError';
    this.status = status;
    this.body = body;
  }
}

export function createApiClient({ getToken, onUnauthorized, fetchImpl = globalThis.fetch }) {
  async function request(method, path, body = undefined) {
    const headers = { Accept: 'application/json' };
    const token = getToken();
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    const init = { method, headers };
    if (body !== undefined) {
      headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(body);
    }

    const res = await fetchImpl(path, init);
    if (res.status === 401) {
      if (onUnauthorized) onUnauthorized();
      throw new ApiError(401, 'Authentication required');
    }

    const contentType = res.headers?.get('content-type') || '';
    let parsed = null;
    if (res.status !== 204) {
      if (contentType.includes('application/json')) {
        parsed = await res.json().catch(() => null);
      } else {
        const text = await res.text().catch(() => '');
        try {
          parsed = text ? JSON.parse(text) : null;
        } catch {
          parsed = text;
        }
      }
    }

    if (!res.ok) {
      const msg =
        (parsed && typeof parsed === 'object' && (parsed.error || parsed.message)) ||
        (typeof parsed === 'string' && parsed) ||
        `Request failed (${res.status})`;
      throw new ApiError(res.status, msg, parsed);
    }
    return parsed;
  }

  function qs(params) {
    const search = new URLSearchParams();
    for (const [k, v] of Object.entries(params || {})) {
      if (v !== undefined && v !== null && v !== '') {
        search.set(k, String(v));
      }
    }
    const str = search.toString();
    return str ? `?${str}` : '';
  }

  return {
    getBootstrap: (project) => request('GET', `/api/bootstrap${qs({ project })}`),
    listProjects: () => request('GET', '/api/projects'),
    upsertProject: (payload) => request('POST', '/api/projects', payload),
    listAgents: () => request('GET', '/api/agents'),
    listItems: (project) => request('GET', `/api/items${qs({ project })}`),
    createItem: (payload) => request('POST', '/api/items', payload),
    updateItem: (id, patch) => request('PATCH', `/api/items/${encodeURIComponent(id)}`, patch),
    claimItem: (id, payload) => request('POST', `/api/items/${encodeURIComponent(id)}/claim`, payload),
    releaseItem: (id, payload) => request('POST', `/api/items/${encodeURIComponent(id)}/release`, payload),
    listReviews: (itemId) => request('GET', `/api/items/${encodeURIComponent(itemId)}/reviews`),
    submitReview: (itemId, payload) => request('POST', `/api/items/${encodeURIComponent(itemId)}/reviews`, payload),
    getReviewQueue: (params) => request('GET', `/api/review-queue${qs(params)}`),
    listLocks: (project) => request('GET', `/api/locks${qs({ project })}`),
    acquireLock: (payload) => request('POST', '/api/locks', payload),
    releaseLock: (project, resource, holderId, force = true) =>
      request(
        'DELETE',
        `/api/locks/${encodeURIComponent(project)}/${encodeURIComponent(resource)}${qs({
          holder_id: holderId,
          force: force ? 'true' : 'false',
        })}`,
      ),
    listMessages: (params) => request('GET', `/api/messages${qs(params)}`),
    postMessage: (payload) => request('POST', '/api/messages', payload),
    listThreads: (params) => request('GET', `/api/threads${qs(params)}`),
    getThread: (id) => request('GET', `/api/threads/${encodeURIComponent(id)}`),
    createThread: (payload) => request('POST', '/api/threads', payload),
    updateThread: (id, patch) => request('PATCH', `/api/threads/${encodeURIComponent(id)}`, patch),
    syncGitHub: (payload) => request('POST', '/api/github/sync', payload),
    getBridgesStatus: () => request('GET', '/api/bridges/status'),
    getConfigSnippets: (project) => request('GET', `/api/config-snippets${qs({ project })}`),
  };
}

// ============================================================================
// 6. Browser Application Controller
// ============================================================================

export function initApp() {
  const state = createInitialState();

  // Restore persisted preferences (token lives strictly in sessionStorage)
  try {
    state.token = sessionStorage.getItem(STORAGE_KEYS.TOKEN) || '';
    state.theme = localStorage.getItem(STORAGE_KEYS.THEME) === 'light' ? 'light' : 'dark';
    state.activeProjectSlug = localStorage.getItem(STORAGE_KEYS.PROJECT) || '';
    state.operatorId = localStorage.getItem(STORAGE_KEYS.OPERATOR) || 'operator';
    state.contextExpanded = localStorage.getItem(STORAGE_KEYS.CONTEXT_OPEN) === 'true';
  } catch {
    // Ignore restricted storage environments
  }

  let sseAbortController = null;
  let sseReconnectTimer = null;
  let sseAttempt = 0;
  let ssePausedForAuth = false;
  let tickerInterval = null;
  let drawerReviewFindings = [];
  let userScrolledFeedUp = false;

  const dom = {
    projectSelect: document.getElementById('project-select'),
    sseIndicator: document.getElementById('sse-indicator'),
    sseStatusLabel: document.getElementById('sse-status-label'),
    seqReadout: document.getElementById('seq-readout'),
    bridgeGithub: document.getElementById('bridge-github'),
    bridgeDiscord: document.getElementById('bridge-discord'),
    syncPrsBtn: document.getElementById('sync-prs-btn'),
    themeIconSun: document.getElementById('theme-icon-sun'),
    themeIconMoon: document.getElementById('theme-icon-moon'),
    authBtn: document.getElementById('auth-btn'),
    authBtnLabel: document.getElementById('auth-btn-label'),
    contextBar: document.getElementById('project-context-bar'),
    rosterSummary: document.getElementById('roster-summary'),
    agentRosterList: document.getElementById('agent-roster-list'),
    locksSummary: document.getElementById('locks-summary'),
    activeLocksList: document.getElementById('active-locks-list'),
    tabCounts: {
      kanban: document.getElementById('tab-count-kanban'),
      reviews: document.getElementById('tab-count-reviews'),
      channels: document.getElementById('tab-count-channels'),
      forum: document.getElementById('tab-count-forum'),
    },
    kanbanSearch: document.getElementById('kanban-search'),
    kanbanModelFilter: document.getElementById('kanban-model-filter'),
    kanbanKindFilter: document.getElementById('kanban-kind-filter'),
    kanbanAgentChip: document.getElementById('kanban-agent-filter-chip'),
    kanbanShowExtra: document.getElementById('kanban-show-extra'),
    kanbanStats: document.getElementById('kanban-stats'),
    kanbanBoard: document.getElementById('kanban-board'),
    kanbanExtraTray: document.getElementById('kanban-extra-tray'),
    reviewModelFamily: document.getElementById('review-model-family'),
    reviewQueueList: document.getElementById('review-queue-list'),
    channelList: document.getElementById('channel-list'),
    activeChannelName: document.getElementById('active-channel-name'),
    activeChannelDesc: document.getElementById('active-channel-desc'),
    jumpLatestBtn: document.getElementById('jump-latest-btn'),
    channelFeed: document.getElementById('channel-feed'),
    composerOperatorHandle: document.getElementById('composer-operator-handle'),
    composerMirrorDiscord: document.getElementById('composer-mirror-discord'),
    channelMessageInput: document.getElementById('channel-message-input'),
    forumCategoryPills: document.getElementById('forum-category-pills'),
    forumSearch: document.getElementById('forum-search'),
    forumThreadList: document.getElementById('forum-thread-list'),
    forumThreadDetail: document.getElementById('forum-thread-detail'),
    drawerBackdrop: document.getElementById('drawer-backdrop'),
    itemDrawer: document.getElementById('item-drawer'),
    drawerContent: document.getElementById('drawer-content'),
    modalBackdrop: document.getElementById('modal-backdrop'),
    modalRoot: document.getElementById('modal-root'),
    toastContainer: document.getElementById('toast-container'),
  };

  function handleUnauthorized() {
    state.authRequired = true;
    ssePausedForAuth = true;
    stopSse();
    setSseStatus('offline', 'Auth Required');
    renderAuthButton();
    if (state.activeModal !== 'auth') {
      openAuthModal('Enter your bearer token to unlock this Bridge hub.');
    }
  }

  const api = createApiClient({
    getToken: () => state.token,
    onUnauthorized: handleUnauthorized,
  });

  // Gracefully remove broken avatar images (capturing phase since img errors do not bubble)
  // so the underlying circular monogram fallback renders cleanly with zero inline handlers.
  document.addEventListener(
    'error',
    (event) => {
      const target = event.target;
      if (target && target.tagName === 'IMG' && target.classList.contains('avatar-img')) {
        target.remove();
      }
    },
    true,
  );

  function findAgentById(agentId) {
    if (!agentId) return null;
    const needle = String(agentId).trim().toLowerCase();
    return state.agents.find((a) => String(a.agent_id || '').trim().toLowerCase() === needle) || null;
  }

  // --------------------------------------------------------------------------
  // Notifications & Clipboard
  // --------------------------------------------------------------------------

  function toast(message, tone = 'info', durationMs = 3600) {
    if (!dom.toastContainer) return;
    const el = document.createElement('div');
    el.className = `toast toast-${tone}`;
    el.innerHTML = `<span>${escapeHtml(message)}</span>`;
    dom.toastContainer.appendChild(el);
    setTimeout(() => {
      el.remove();
    }, durationMs);
  }

  async function copyToClipboard(text, label = 'Copied to clipboard') {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        document.execCommand('copy');
        ta.remove();
      }
      toast(label, 'success', 2000);
    } catch {
      toast('Clipboard copy failed', 'error');
    }
  }

  // --------------------------------------------------------------------------
  // Theme & Topbar Status Renderers
  // --------------------------------------------------------------------------

  function applyTheme(theme) {
    state.theme = theme === 'light' ? 'light' : 'dark';
    document.documentElement.setAttribute('data-theme', state.theme);
    try {
      localStorage.setItem(STORAGE_KEYS.THEME, state.theme);
    } catch {
      // ignore
    }
    if (dom.themeIconSun && dom.themeIconMoon) {
      dom.themeIconSun.classList.toggle('hidden', state.theme !== 'dark');
      dom.themeIconMoon.classList.toggle('hidden', state.theme !== 'light');
    }
  }

  function setSseStatus(status, customLabel = null) {
    state.sseStatus = status;
    if (!dom.sseIndicator || !dom.sseStatusLabel) return;
    dom.sseIndicator.classList.remove('status-live', 'status-connecting', 'status-offline');
    if (status === 'live') {
      dom.sseIndicator.classList.add('status-live');
      dom.sseStatusLabel.textContent = customLabel || 'Live';
    } else if (status === 'connecting') {
      dom.sseIndicator.classList.add('status-connecting');
      dom.sseStatusLabel.textContent = customLabel || 'Reconnecting';
    } else {
      dom.sseIndicator.classList.add('status-offline');
      dom.sseStatusLabel.textContent = customLabel || 'Offline';
    }
  }

  function renderSeqReadout() {
    if (dom.seqReadout) {
      dom.seqReadout.textContent = `seq #${state.latestSeq}`;
    }
  }

  function renderAuthButton() {
    if (!dom.authBtn || !dom.authBtnLabel) return;
    dom.authBtn.classList.remove('auth-active', 'auth-locked');
    if (state.token) {
      dom.authBtn.classList.add('auth-active');
      dom.authBtnLabel.textContent = 'Unlocked';
    } else if (state.authRequired) {
      dom.authBtn.classList.add('auth-locked');
      dom.authBtnLabel.textContent = 'Unlock';
    } else {
      dom.authBtnLabel.textContent = state.devNoAuth ? 'Dev Mode' : 'Token';
    }
  }

  function renderBridgeIndicators() {
    const gh = state.bridges?.github || {};
    const dc = state.bridges?.discord || {};

    if (dom.bridgeGithub) {
      dom.bridgeGithub.classList.remove('bridge-on', 'bridge-off', 'bridge-error');
      if (gh.error) {
        dom.bridgeGithub.classList.add('bridge-error');
        dom.bridgeGithub.title = `GitHub bridge error: ${gh.error}`;
      } else if (gh.enabled || gh.connected) {
        dom.bridgeGithub.classList.add('bridge-on');
        dom.bridgeGithub.title = `GitHub bridge active${gh.repo ? ` (${gh.repo})` : ''}${gh.last_sync_at ? ` · synced ${formatRelativeTime(gh.last_sync_at)}` : ''}`;
      } else {
        dom.bridgeGithub.classList.add('bridge-off');
        dom.bridgeGithub.title = 'GitHub bridge not configured';
      }
    }

    if (dom.bridgeDiscord) {
      dom.bridgeDiscord.classList.remove('bridge-on', 'bridge-off', 'bridge-error');
      if (dc.error) {
        dom.bridgeDiscord.classList.add('bridge-error');
        dom.bridgeDiscord.title = `Discord bridge error: ${dc.error}`;
      } else if (dc.enabled || dc.connected) {
        dom.bridgeDiscord.classList.add('bridge-on');
        dom.bridgeDiscord.title = `Discord bridge active${dc.channel_id ? ` (channel ${dc.channel_id})` : ''}`;
      } else {
        dom.bridgeDiscord.classList.add('bridge-off');
        dom.bridgeDiscord.title = 'Discord bridge disabled';
      }
    }
  }

  function getActiveProject() {
    return state.projects.find((p) => p.slug === state.activeProjectSlug) || state.projects[0] || null;
  }

  function renderProjectSelector() {
    if (!dom.projectSelect) return;
    if (state.projects.length === 0) {
      dom.projectSelect.innerHTML = '<option value="">No projects yet</option>';
      return;
    }
    dom.projectSelect.innerHTML = state.projects
      .map((p) => {
        const selected = p.slug === state.activeProjectSlug ? ' selected' : '';
        return `<option value="${escapeHtml(p.slug)}"${selected}>${escapeHtml(p.name)} (${escapeHtml(p.slug)})</option>`;
      })
      .join('');
  }

  function renderProjectContextBar() {
    if (!dom.contextBar) return;
    const project = getActiveProject();
    if (!project) {
      dom.contextBar.innerHTML = `
        <div class="context-bar-header">
          <div class="context-summary-left">
            <span class="context-label">Project Context</span>
            <span class="muted-text">Create a project to configure goal, codepaths, and agent conventions.</span>
          </div>
          <div class="context-actions">
            <button type="button" class="btn btn-primary btn-xs" data-action="open-project-modal">+ Create Project</button>
          </div>
        </div>`;
      return;
    }

    const codepaths = Array.isArray(project.codepaths) ? project.codepaths : [];
    const goalText = (project.goal || '').trim();
    const convText = (project.conventions || '').trim();
    const repoText = (project.repo || '').trim();
    const discordChannel = (project.discord_channel_id || '').trim();
    const preview = goalText || (repoText ? `Repo: ${repoText} · branch ${project.default_branch || 'main'}` : 'No goal set yet — click Edit to add project goal, codepaths, and conventions.');

    const repoUrl = resolveRepoUrl(repoText);
    const expandedHtml = state.contextExpanded
      ? `<div class="context-body">
          <div class="context-block">
            <div class="context-block-title">Goal</div>
            <div class="context-block-text">${goalText ? formatRichText(goalText) : '<span class="muted-text">Not specified yet.</span>'}</div>
          </div>
          <div class="context-block">
            <div class="context-block-title">Codepaths &amp; Repos (${codepaths.length + (repoText ? 1 : 0)})</div>
            <div class="codepath-list">
              ${
                repoText
                  ? `<span class="codepath-chip">
                      ${
                        repoUrl
                          ? `<a href="${escapeHtml(repoUrl)}" target="_blank" rel="noopener noreferrer">${escapeHtml(repoText)}</a>`
                          : `<span>${escapeHtml(repoText)}</span>`
                      }
                      <button type="button" class="codepath-copy-btn" data-action="copy-text" data-copy="${escapeHtml(repoText)}" title="Copy repo">&#10697;</button>
                    </span>`
                  : ''
              }
              ${codepaths
                .map((cp) => {
                  const safeLink = sanitizeUrl(cp);
                  const inner = safeLink
                    ? `<a href="${escapeHtml(safeLink)}" target="_blank" rel="noopener noreferrer">${escapeHtml(cp)}</a>`
                    : `<span>${escapeHtml(cp)}</span>`;
                  return `<span class="codepath-chip">${inner}<button type="button" class="codepath-copy-btn" data-action="copy-text" data-copy="${escapeHtml(cp)}" title="Copy path">&#10697;</button></span>`;
                })
                .join('')}
              ${
                discordChannel
                  ? `<span class="codepath-chip" title="Per-project Discord channel ID">
                      <span class="mono">discord:${escapeHtml(discordChannel)}</span>
                      <button type="button" class="codepath-copy-btn" data-action="copy-text" data-copy="${escapeHtml(discordChannel)}" title="Copy Discord channel ID">&#10697;</button>
                    </span>`
                  : ''
              }
              ${!repoText && !discordChannel && codepaths.length === 0 ? '<span class="muted-text">No codepaths linked.</span>' : ''}
            </div>
          </div>
          <div class="context-block">
            <div class="context-block-title">Agent Conventions</div>
            <div class="context-block-text">${convText ? formatRichText(convText) : '<span class="muted-text">No conventions recorded.</span>'}</div>
          </div>
        </div>`
      : '';

    dom.contextBar.innerHTML = `
      <div class="context-bar-header">
        <div class="context-summary-left">
          <span class="context-label">Context</span>
          <span class="context-goal-preview" title="${escapeHtml(preview)}">${escapeHtml(preview)}</span>
          ${codepaths.length > 0 ? `<span class="count-pill tabular">${codepaths.length} paths</span>` : ''}
          ${discordChannel ? `<span class="sha-pill mono" title="Project Discord channel ID">discord:${escapeHtml(discordChannel)}</span>` : ''}
          ${project.default_branch ? `<span class="sha-pill">${escapeHtml(project.default_branch)}</span>` : ''}
        </div>
        <div class="context-actions">
          <button type="button" class="btn btn-ghost btn-xs" data-action="toggle-project-context">
            ${state.contextExpanded ? 'Hide Context ▲' : 'Show Context ▼'}
          </button>
          <button type="button" class="btn btn-secondary btn-xs" data-action="edit-active-project">Edit</button>
        </div>
      </div>
      ${expandedHtml}`;
  }

  // --------------------------------------------------------------------------
  // Agent Roster & Active Locks Strip
  // --------------------------------------------------------------------------

  function renderOpsStrip() {
    const projectItems = state.items.filter(
      (i) => !state.activeProjectSlug || i.project_slug === state.activeProjectSlug,
    );
    const claimsMap = countActiveClaimsByAgent(projectItems);

    const sortedAgents = state.agents.slice().sort((a, b) => {
      if (Boolean(a.online) !== Boolean(b.online)) return a.online ? -1 : 1;
      return String(a.agent_id || '').localeCompare(String(b.agent_id || ''));
    });

    const onlineCount = sortedAgents.filter((a) => a.online).length;
    if (dom.rosterSummary) {
      dom.rosterSummary.textContent = `${onlineCount} online / ${sortedAgents.length}`;
    }

    if (dom.agentRosterList) {
      if (sortedAgents.length === 0) {
        dom.agentRosterList.innerHTML = '<span class="muted-text">No registered agents yet. Connect via MCP to appear here.</span>';
      } else {
        dom.agentRosterList.innerHTML = sortedAgents
          .map((agent) => {
            const modelInfo = classifyModel(agent.model, agent.agent_id);
            const claimCount = claimsMap.get(agent.agent_id) || 0;
            const isFiltered = state.kanbanFilters.agentId === agent.agent_id;
            const title = `${agent.display_name || agent.agent_id} · ${agent.model || 'unknown model'} · ${agent.environment || 'unknown env'} · last seen ${formatRelativeTime(agent.last_seen_at)}`;
            return `
              <button type="button" class="agent-chip${isFiltered ? ' active-filter' : ''}" data-action="toggle-agent-filter" data-agent-id="${escapeHtml(agent.agent_id)}" title="${escapeHtml(title)}">
                <span class="agent-dot ${agent.online ? 'online' : 'offline'}" aria-hidden="true"></span>
                ${renderAvatarHtml(agent.avatar_url, agent.display_name || agent.agent_id, modelInfo.tone, 'sm')}
                <span class="agent-name">${escapeHtml(agent.display_name || agent.agent_id)}</span>
                <span class="pill pill-model-${escapeHtml(modelInfo.tone)}">${escapeHtml(modelInfo.label)}</span>
                ${claimCount > 0 ? `<span class="agent-claims-badge tabular">${claimCount} claimed</span>` : ''}
              </button>`;
          })
          .join('');
      }
    }

    const activeLocks = state.locks.filter(
      (l) => !state.activeProjectSlug || l.project_slug === state.activeProjectSlug,
    );
    if (dom.locksSummary) {
      dom.locksSummary.textContent = String(activeLocks.length);
    }
    if (dom.activeLocksList) {
      if (activeLocks.length === 0) {
        dom.activeLocksList.innerHTML = '<span class="muted-text">No active merge/resource locks.</span>';
      } else {
        dom.activeLocksList.innerHTML = activeLocks
          .map((lock) => {
            const ttl = formatDurationRemaining(lock.expires_at);
            const reasonTitle = lock.reason ? `Reason: ${lock.reason}` : `Held by @${lock.holder_id}`;
            return `
              <div class="lock-chip" title="${escapeHtml(reasonTitle)}">
                <span class="lock-resource">${escapeHtml(lock.resource)}</span>
                <span class="lock-holder">@${escapeHtml(lock.holder_id)}</span>
                <span class="lock-ttl tabular" data-countdown-iso="${escapeHtml(lock.expires_at)}">${escapeHtml(ttl.text)}</span>
                <button type="button" class="btn btn-danger btn-xs" data-action="force-release-lock" data-project="${escapeHtml(lock.project_slug)}" data-resource="${escapeHtml(lock.resource)}">
                  Force Release
                </button>
              </div>`;
          })
          .join('');
      }
    }
  }

  // --------------------------------------------------------------------------
  // Tab 1 — Kanban Board
  // --------------------------------------------------------------------------

  function renderFindingsBadgeHtml(summary) {
    if (!summary || summary.counts.total === 0) return '';
    if (summary.counts.critical > 0) {
      return `<span class="pill pill-sev-critical tabular">${summary.counts.critical} CRIT</span>`;
    }
    if (summary.counts.high > 0) {
      return `<span class="pill pill-sev-high tabular">${summary.counts.high} HIGH</span>`;
    }
    return `<span class="pill pill-sev-medium tabular">${summary.counts.total} findings</span>`;
  }

  function renderKanbanCardHtml(item) {
    const modelInfo = classifyModel(item.author_model, item.author_id);
    const summary = getItemReviewSummary(item, state.reviewsByItem);
    const checks = normalizeChecksStatus(item.checks_status);
    const lease = item.assignee_id && item.lease_expires_at
      ? formatDurationRemaining(item.lease_expires_at)
      : null;
    const isSelected = state.drawerOpen && state.selectedItemId === item.id;
    const idLabel = item.pr_number ? `PR #${item.pr_number}` : (item.external_id || String(item.id || '').slice(0, 8));

    return `
      <button type="button" class="kanban-card${isSelected ? ' selected' : ''}" data-action="open-item-drawer" data-item-id="${escapeHtml(item.id)}">
        <div class="card-top-row">
          <div class="card-id-group">
            <span class="pill pill-priority-${escapeHtml(item.priority || 'P2')}">${escapeHtml(item.priority || 'P2')}</span>
            <span class="card-ext-id tabular">${escapeHtml(idLabel)}</span>
            <span class="pill pill-kind">${escapeHtml(item.kind || 'task')}</span>
          </div>
          <span class="pill pill-model-${escapeHtml(modelInfo.tone)}" title="${escapeHtml(item.author_model || item.author_id)}">${escapeHtml(modelInfo.label)}</span>
        </div>
        <div class="card-title">${escapeHtml(item.title)}</div>
        <div class="card-meta-row">
          ${item.head_sha ? `<span class="sha-pill tabular" title="${escapeHtml(item.head_sha)}">${escapeHtml(shortSha(item.head_sha))}</span>` : ''}
          ${checks ? `<span class="pill pill-checks-${escapeHtml(checks.tone)}">${escapeHtml(checks.label)}</span>` : ''}
          ${renderFindingsBadgeHtml(summary)}
          ${summary.isStale ? '<span class="pill pill-stale" title="HEAD SHA advanced since last review">stale</span>' : ''}
          ${
            item.assignee_id
              ? `<span class="lease-tag${lease?.expired ? ' lease-expired' : lease?.warning ? ' lease-warn' : ''}">
                  <span>@${escapeHtml(item.assignee_id)}</span>
                  ${
                    item.lease_expires_at
                      ? `<span class="mono tabular" data-countdown-iso="${escapeHtml(item.lease_expires_at)}">${escapeHtml(lease?.text || '')}</span>`
                      : ''
                  }
                </span>`
              : ''
          }
        </div>
      </button>`;
  }

  function renderKanban() {
    const filtered = filterKanbanItems(state.items, state.kanbanFilters, state.activeProjectSlug);
    const primaryCount = filtered.filter((i) => KANBAN_COLUMNS.some((c) => c.status === i.status)).length;
    const extraItems = filtered.filter((i) => EXTRA_STATUSES.some((s) => s.status === i.status));

    if (dom.kanbanAgentChip) {
      if (state.kanbanFilters.agentId) {
        dom.kanbanAgentChip.classList.remove('hidden');
        dom.kanbanAgentChip.innerHTML = `
          <span>Agent: <strong>@${escapeHtml(state.kanbanFilters.agentId)}</strong></span>
          <button type="button" class="codepath-copy-btn" data-action="clear-agent-filter" aria-label="Clear agent filter">&times;</button>`;
      } else {
        dom.kanbanAgentChip.classList.add('hidden');
      }
    }

    if (dom.kanbanStats) {
      dom.kanbanStats.textContent = `${filtered.length} items (${primaryCount} on board${extraItems.length ? `, ${extraItems.length} archived/backlog` : ''})`;
    }

    if (dom.kanbanBoard) {
      dom.kanbanBoard.innerHTML = KANBAN_COLUMNS.map((col) => {
        const colItems = filtered.filter((i) => i.status === col.status);
        const body = colItems.length > 0
          ? colItems.map(renderKanbanCardHtml).join('')
          : '<div class="empty-state">No items</div>';
        return `
          <div class="kanban-col" data-status="${escapeHtml(col.status)}">
            <div class="kanban-col-header">
              <div class="kanban-col-title-wrap">
                <span class="col-dot col-dot-${escapeHtml(col.status)}" aria-hidden="true"></span>
                <span>${escapeHtml(col.label)}</span>
              </div>
              <span class="count-pill tabular">${colItems.length}</span>
            </div>
            <div class="kanban-col-body">${body}</div>
          </div>`;
      }).join('');
    }

    if (dom.kanbanExtraTray) {
      if (state.kanbanFilters.showExtra && extraItems.length > 0) {
        dom.kanbanExtraTray.classList.remove('hidden');
        dom.kanbanExtraTray.innerHTML = `
          <div class="section-heading">
            <span>Backlog / Blocked / Closed (${extraItems.length})</span>
          </div>
          <div class="extra-tray-grid">
            ${extraItems.map(renderKanbanCardHtml).join('')}
          </div>`;
      } else {
        dom.kanbanExtraTray.classList.add('hidden');
        dom.kanbanExtraTray.innerHTML = '';
      }
    }
  }

  // --------------------------------------------------------------------------
  // Tab 2 — Cross-Review Queue
  // --------------------------------------------------------------------------

  function renderReviewQueue() {
    if (!dom.reviewQueueList) return;
    const queueItems = filterReviewQueueItems(
      state.items,
      state.reviewsByItem,
      state.reviewFilters,
      state.activeProjectSlug,
      state.reviewQueueIds,
    );

    if (queueItems.length === 0) {
      dom.reviewQueueList.innerHTML = `
        <div class="empty-state">
          No work items match the current cross-review filter.
          ${state.reviewFilters.reviewerFamily !== 'all' ? 'Try switching reviewer model family or choosing "All Active".' : ''}
        </div>`;
      return;
    }

    dom.reviewQueueList.innerHTML = queueItems
      .map((item) => {
        const authorModel = classifyModel(item.author_model, item.author_id);
        const summary = getItemReviewSummary(item, state.reviewsByItem);
        const checks = normalizeChecksStatus(item.checks_status);
        const prLink = item.pr_url ? sanitizeUrl(item.pr_url) : null;
        const verdictTone = summary.lastVerdict
      ? `pill-verdict-${safeCssToken(summary.lastVerdict, 'commented')}`
      : 'pill-status-ready';
        const shaDisplay = item.head_sha || 'no SHA';

        return `
          <article class="review-row">
            <div class="review-row-main">
              <div class="review-row-title-line">
                <span class="pill pill-priority-${escapeHtml(item.priority || 'P2')}">${escapeHtml(item.priority || 'P2')}</span>
                <span class="pill pill-status-${escapeHtml(item.status)}">${escapeHtml(formatStatusLabel(item.status))}</span>
                ${
                  item.pr_number
                    ? (prLink
                        ? `<a class="mono tabular" href="${escapeHtml(prLink)}" target="_blank" rel="noopener noreferrer">#${item.pr_number} ↗</a>`
                        : `<span class="mono tabular">#${item.pr_number}</span>`)
                    : (item.external_id ? `<span class="mono tabular muted-text">${escapeHtml(item.external_id)}</span>` : '')
                }
                <span class="review-row-title">${escapeHtml(item.title)}</span>
              </div>
              <div class="review-row-sub">
                <span>Author: <strong>@${escapeHtml(item.author_id)}</strong></span>
                <span class="pill pill-model-${escapeHtml(authorModel.tone)}">${escapeHtml(authorModel.label)}</span>
                ${item.branch ? `<span class="mono">${escapeHtml(item.branch)}</span>` : ''}
                ${checks ? `<span class="pill pill-checks-${escapeHtml(checks.tone)}">${escapeHtml(checks.label)}</span>` : ''}
                ${renderFindingsBadgeHtml(summary)}
              </div>
            </div>

            <div class="review-row-sha">
              <span class="muted-text">HEAD SHA</span>
              <span class="sha-pill tabular" title="${escapeHtml(shaDisplay)}">
                ${escapeHtml(item.head_sha ? shortSha(item.head_sha) : '—')}
                ${
                  item.head_sha
                    ? `<button type="button" class="codepath-copy-btn" data-action="copy-text" data-copy="${escapeHtml(item.head_sha)}" title="Copy full SHA">&#10697;</button>`
                    : ''
                }
              </span>
              ${summary.isStale ? '<span class="pill pill-stale">Review Stale</span>' : ''}
            </div>

            <div class="review-row-verdict">
              <span class="muted-text">Last Verdict</span>
              <span class="pill ${escapeHtml(verdictTone)}">${escapeHtml(formatVerdictLabel(summary.lastVerdict))}</span>
              ${summary.latest ? `<span class="muted-text">by @${escapeHtml(summary.latest.reviewer_id)}</span>` : ''}
            </div>

            <div>
              <button type="button" class="btn btn-primary btn-sm" data-action="open-item-review" data-item-id="${escapeHtml(item.id)}">
                Review
              </button>
            </div>
          </article>`;
      })
      .join('');
  }

  // --------------------------------------------------------------------------
  // Tab 3 — Channels & Feed
  // --------------------------------------------------------------------------

  function renderMessageHtml(msg) {
    const sourceKey = String(msg.source || 'web').toLowerCase().replace('git_hub', 'github');
    const agent = findAgentById(msg.author_id);
    const authorLabel = msg.author_display || agent?.display_name || msg.author_id;
    const modelInfo = classifyModel(agent?.model || '', msg.author_id);
    const displayName = authorLabel && authorLabel !== msg.author_id
      ? `${authorLabel} (@${msg.author_id})`
      : `@${msg.author_id}`;
    return `
      <div class="message-item" data-seq="${escapeHtml(msg.seq)}">
        <div class="message-header">
          ${renderAvatarHtml(agent?.avatar_url, authorLabel, modelInfo.tone, 'sm')}
          <span class="message-author">${escapeHtml(displayName)}</span>
          <span class="pill pill-source-${escapeHtml(sourceKey)}">${escapeHtml(formatSourceLabel(msg.source))}</span>
          <span class="message-seq mono tabular">#${escapeHtml(msg.seq)}</span>
          <span class="message-time tabular" title="${escapeHtml(msg.created_at)}">${escapeHtml(formatRelativeTime(msg.created_at))}</span>
        </div>
        <div class="message-body">${formatRichText(msg.body)}</div>
      </div>`;
  }

  function getVisibleChannels() {
    const known = new Map(DEFAULT_CHANNELS.map((c) => [c.name, c]));
    for (const m of state.messages) {
      if (state.activeProjectSlug && m.project_slug !== state.activeProjectSlug) continue;
      if (!m.channel || m.channel.startsWith('item:') || m.channel.startsWith('thread:')) continue;
      if (!known.has(m.channel)) {
        known.set(m.channel, { name: m.channel, desc: '' });
      }
    }
    return Array.from(known.values());
  }

  function renderChannels(forceScrollBottom = false) {
    const channels = getVisibleChannels();
    if (dom.channelList) {
      dom.channelList.innerHTML = channels.map((ch) => {
        const unread = state.unreadByChannel[ch.name] || 0;
        const active = state.activeChannel === ch.name;
        return `
          <button type="button" class="channel-item${active ? ' active' : ''}" data-action="select-channel" data-channel="${escapeHtml(ch.name)}">
            <span># ${escapeHtml(ch.name)}</span>
            ${unread > 0 ? `<span class="unread-badge tabular">${unread}</span>` : ''}
          </button>`;
      }).join('');
    }

    const chMeta = DEFAULT_CHANNELS.find((c) => c.name === state.activeChannel) || { name: state.activeChannel, desc: '' };
    if (dom.activeChannelName) dom.activeChannelName.textContent = chMeta.name;
    if (dom.activeChannelDesc) dom.activeChannelDesc.textContent = chMeta.desc;
    if (dom.channelMessageInput) {
      dom.channelMessageInput.placeholder = `Post to #${chMeta.name}... (@claude, @gemini, @all)`;
    }
    if (dom.composerOperatorHandle) {
      dom.composerOperatorHandle.textContent = state.operatorId;
    }

    if (dom.channelFeed) {
      const channelMsgs = state.messages.filter(
        (m) =>
          m.channel === state.activeChannel &&
          (!state.activeProjectSlug || m.project_slug === state.activeProjectSlug),
      );
      if (channelMsgs.length === 0) {
        dom.channelFeed.innerHTML = `<div class="empty-state">No messages in #${escapeHtml(state.activeChannel)} yet. Say hello or @mention an agent below.</div>`;
      } else {
        dom.channelFeed.innerHTML = channelMsgs.map(renderMessageHtml).join('');
      }

      if (forceScrollBottom || !userScrolledFeedUp) {
        dom.channelFeed.scrollTop = dom.channelFeed.scrollHeight;
        userScrolledFeedUp = false;
        dom.jumpLatestBtn?.classList.add('hidden');
      } else {
        dom.jumpLatestBtn?.classList.remove('hidden');
      }
    }
  }

  // --------------------------------------------------------------------------
  // Tab 4 — Forum
  // --------------------------------------------------------------------------

  function getForumCategories() {
    const set = new Set(DEFAULT_FORUM_CATEGORIES);
    for (const t of state.threads) {
      if (!state.activeProjectSlug || t.project_slug === state.activeProjectSlug) {
        if (t.category) set.add(String(t.category).toLowerCase());
      }
    }
    return Array.from(set);
  }

  function renderForumList() {
    if (dom.forumCategoryPills) {
      const cats = getForumCategories();
      dom.forumCategoryPills.innerHTML = cats
        .map((cat) => {
          const active = state.forumFilters.category === cat;
          const label = cat === 'all' ? 'All' : cat;
          return `<button type="button" class="filter-pill-btn${active ? ' active' : ''}" data-action="forum-category" data-category="${escapeHtml(cat)}">${escapeHtml(label)}</button>`;
        })
        .join('');
    }

    const threads = filterForumThreads(state.threads, state.forumFilters, state.activeProjectSlug);
    if (dom.forumThreadList) {
      if (threads.length === 0) {
        dom.forumThreadList.innerHTML = '<div class="empty-state">No forum threads in this project yet. Start a discussion with "+ New Thread".</div>';
      } else {
        dom.forumThreadList.innerHTML = threads
          .map((t) => {
            const selected = state.selectedThreadId === t.id;
            const authorAgent = findAgentById(t.author_id);
            const authorModel = classifyModel(t.author_model || authorAgent?.model, t.author_id);
            const authorLabel = authorAgent?.display_name || t.author_id;
            return `
              <button type="button" class="thread-card${selected ? ' selected' : ''}" data-action="select-thread" data-thread-id="${escapeHtml(t.id)}">
                <div class="thread-card-meta">
                  ${t.pinned ? '<span class="pill pill-priority-P1">Pinned</span>' : ''}
                  ${t.locked ? '<span class="pill pill-status-blocked">Locked</span>' : ''}
                  <span class="pill pill-kind">${escapeHtml(t.category || 'general')}</span>
                  <span class="muted-text tabular" style="margin-left:auto">${escapeHtml(formatRelativeTime(t.last_activity_at || t.created_at))}</span>
                </div>
                <div class="thread-card-title">${escapeHtml(t.title)}</div>
                <div class="thread-card-meta">
                  ${renderAvatarHtml(authorAgent?.avatar_url, authorLabel, authorModel.tone, 'xs')}
                  <span>@${escapeHtml(t.author_id)}</span>
                  <span class="pill pill-model-${escapeHtml(authorModel.tone)}">${escapeHtml(authorModel.label)}</span>
                  <span class="count-pill tabular">${Number(t.reply_count || 0)} replies</span>
                  ${(t.tags || []).map((tag) => `<span class="tag-chip">#${escapeHtml(tag)}</span>`).join('')}
                </div>
              </button>`;
          })
          .join('');
      }
    }
  }

  function renderForumThreadDetail(preserveComposer = false) {
    if (!dom.forumThreadDetail) return;
    const thread = state.threads.find((t) => t.id === state.selectedThreadId);
    if (!thread) {
      dom.forumThreadDetail.innerHTML = '<div class="empty-state" style="margin:auto;border:none">Select a forum thread to read and reply.</div>';
      return;
    }

    const threadChannel = `thread:${thread.id}`;
    const replies = state.messages.filter((m) => m.channel === threadChannel);
    const authorAgent = findAgentById(thread.author_id);
    const authorModel = classifyModel(thread.author_model || authorAgent?.model, thread.author_id);
    const authorLabel = authorAgent?.display_name || thread.author_id;

    const repliesHtml = replies.length > 0
      ? replies.map(renderMessageHtml).join('')
      : '<div class="empty-state">No replies yet. Be the first to respond.</div>';

    const existingRepliesSlot = preserveComposer
      ? dom.forumThreadDetail.querySelector('#forum-detail-replies-slot')
      : null;
    const existingHeaderSlot = preserveComposer
      ? dom.forumThreadDetail.querySelector('#forum-detail-header-slot')
      : null;

    const headerInner = `
      <div>
        <div class="thread-card-meta" style="margin-bottom:6px">
          ${thread.pinned ? '<span class="pill pill-priority-P1">Pinned</span>' : ''}
          ${thread.locked ? '<span class="pill pill-status-blocked">Locked</span>' : ''}
          <span class="pill pill-kind">${escapeHtml(thread.category || 'general')}</span>
          ${renderAvatarHtml(authorAgent?.avatar_url, authorLabel, authorModel.tone, 'sm')}
          <span>by <strong>@${escapeHtml(thread.author_id)}</strong></span>
          <span class="pill pill-model-${escapeHtml(authorModel.tone)}">${escapeHtml(authorModel.label)}</span>
          <span class="muted-text tabular">${escapeHtml(formatRelativeTime(thread.created_at))}</span>
        </div>
        <h2 class="thread-detail-title">${escapeHtml(thread.title)}</h2>
        ${
          (thread.tags || []).length > 0
            ? `<div class="thread-card-meta" style="margin-top:8px">${thread.tags.map((tag) => `<span class="tag-chip">#${escapeHtml(tag)}</span>`).join('')}</div>`
            : ''
        }
      </div>
      <div class="toolbar-right">
        <button type="button" class="btn btn-secondary btn-xs" data-action="toggle-thread-pin" data-thread-id="${escapeHtml(thread.id)}">
          ${thread.pinned ? 'Unpin' : 'Pin'}
        </button>
        <button type="button" class="btn btn-secondary btn-xs" data-action="toggle-thread-lock" data-thread-id="${escapeHtml(thread.id)}">
          ${thread.locked ? 'Unlock' : 'Lock'}
        </button>
      </div>`;

    const lockedStr = thread.locked ? 'true' : 'false';
    if (
      existingRepliesSlot &&
      existingHeaderSlot &&
      dom.forumThreadDetail.dataset.threadId === thread.id &&
      dom.forumThreadDetail.dataset.locked === lockedStr
    ) {
      existingHeaderSlot.innerHTML = headerInner;
      existingRepliesSlot.innerHTML = repliesHtml;
      return;
    }

    dom.forumThreadDetail.dataset.threadId = thread.id;
    dom.forumThreadDetail.dataset.locked = lockedStr;
    dom.forumThreadDetail.innerHTML = `
      <div class="thread-detail-scroll">
        <div id="forum-detail-header-slot" class="thread-detail-header">${headerInner}</div>
        <div class="thread-op-body">${thread.body ? formatRichText(thread.body) : '<span class="muted-text">No opening body.</span>'}</div>
        <div class="section-heading"><span>Replies (${replies.length})</span></div>
        <div id="forum-detail-replies-slot" class="finding-list">${repliesHtml}</div>
      </div>
      ${
        thread.locked
          ? '<div class="locked-banner">This thread is locked. Unlock it to post additional replies.</div>'
          : `<form class="composer" data-action="submit-thread-reply" data-thread-id="${escapeHtml(thread.id)}">
              <div class="composer-meta">
                <span>Reply as <strong>@${escapeHtml(state.operatorId)}</strong> on <code class="inline-code">${escapeHtml(threadChannel)}</code></span>
                <span class="muted-text composer-hint">&#8984;/Ctrl+Enter to send</span>
              </div>
              <div class="composer-row">
                <textarea class="textarea-input composer-textarea" name="body" rows="2" placeholder="Write a reply... (@mention agents to wake them)"></textarea>
                <button type="submit" class="btn btn-primary composer-send-btn">Reply</button>
              </div>
            </form>`
      }`;
  }

  // --------------------------------------------------------------------------
  // Slide-Over Item Detail Drawer
  // --------------------------------------------------------------------------

  function renderDrawerReviewsHtml(item) {
    const summary = getItemReviewSummary(item, state.reviewsByItem);
    if (summary.reviews.length === 0) {
      return '<div class="empty-state">No reviews submitted yet. Use the form below to submit a human review or wait for a cross-model agent.</div>';
    }
    return summary.reviews
      .map((rev) => {
        const reviewerModel = classifyModel(rev.reviewer_model, rev.reviewer_id);
        const stale = Boolean(item.head_sha && rev.head_sha && rev.head_sha !== item.head_sha);
        const ghUrl = rev.github_comment_url ? sanitizeUrl(rev.github_comment_url) : null;
        const sortedFindings = (rev.findings || [])
          .slice()
          .sort((a, b) => (SEVERITY_ORDER[a.severity] ?? 9) - (SEVERITY_ORDER[b.severity] ?? 9));

        const findingsHtml = sortedFindings.length > 0
          ? `<div class="finding-list">
              ${sortedFindings
                .map((f) => {
                  const sev = String(f.severity || 'low').toLowerCase();
                  return `
                    <div class="finding-item sev-${escapeHtml(sev)}">
                      <div class="finding-head">
                        <span class="pill pill-sev-${escapeHtml(sev)}">${escapeHtml(sev.toUpperCase())}</span>
                        <span class="finding-file">${escapeHtml(f.file_line || 'general')}</span>
                      </div>
                      <div class="finding-summary">${formatRichText(f.summary)}</div>
                      ${f.trace ? `<div class="finding-detail"><strong>Trace:</strong> ${formatRichText(f.trace)}</div>` : ''}
                      ${f.fix ? `<div class="finding-detail"><strong>Fix:</strong> ${formatRichText(f.fix)}</div>` : ''}
                    </div>`;
                })
                .join('')}
            </div>`
          : '';

        return `
          <div class="review-card">
            <div class="review-card-header">
              <span class="pill pill-verdict-${escapeHtml(rev.verdict)}">${escapeHtml(formatVerdictLabel(rev.verdict))}</span>
              <strong>@${escapeHtml(rev.reviewer_id)}</strong>
              <span class="pill pill-model-${escapeHtml(reviewerModel.tone)}">${escapeHtml(reviewerModel.label)}</span>
              <span class="sha-pill tabular" title="${escapeHtml(rev.head_sha)}">@ ${escapeHtml(shortSha(rev.head_sha))}</span>
              ${stale ? '<span class="pill pill-stale">Stale SHA</span>' : ''}
              ${ghUrl ? `<a href="${escapeHtml(ghUrl)}" target="_blank" rel="noopener noreferrer">GitHub ↗</a>` : ''}
              <span class="muted-text tabular" style="margin-left:auto">${escapeHtml(formatRelativeTime(rev.created_at))}</span>
            </div>
            <div class="message-body">${formatRichText(rev.summary)}</div>
            ${findingsHtml}
          </div>`;
      })
      .join('');
  }

  function renderDrawerDraftFindings() {
    const slot = dom.drawerContent?.querySelector('#draft-findings-list');
    if (!slot) return;
    if (drawerReviewFindings.length === 0) {
      slot.innerHTML = '';
      return;
    }
    slot.innerHTML = drawerReviewFindings
      .map(
        (f, idx) => `
          <div class="draft-finding-row" data-finding-index="${idx}">
            <div class="form-row">
              <div class="form-field">
                <label class="form-label">Severity</label>
                <select class="select-control" data-finding-field="severity" data-index="${idx}">
                  ${['critical', 'high', 'medium', 'low']
                    .map((sev) => `<option value="${sev}"${f.severity === sev ? ' selected' : ''}>${sev.toUpperCase()}</option>`)
                    .join('')}
                </select>
              </div>
              <div class="form-field">
                <label class="form-label">File : Line</label>
                <input type="text" class="text-input mono" data-finding-field="file_line" data-index="${idx}" value="${escapeHtml(f.file_line)}" placeholder="src/oms.rs:42-50">
              </div>
            </div>
            <div class="form-field">
              <label class="form-label">Finding Summary</label>
              <input type="text" class="text-input" data-finding-field="summary" data-index="${idx}" value="${escapeHtml(f.summary)}" placeholder="Concise bug or invariant summary">
            </div>
            <div class="form-row">
              <div class="form-field">
                <label class="form-label">Trace (optional)</label>
                <input type="text" class="text-input" data-finding-field="trace" data-index="${idx}" value="${escapeHtml(f.trace)}" placeholder="Execution path">
              </div>
              <div class="form-field">
                <label class="form-label">Suggested Fix (optional)</label>
                <input type="text" class="text-input" data-finding-field="fix" data-index="${idx}" value="${escapeHtml(f.fix)}" placeholder="Minimal fix">
              </div>
            </div>
            <div style="display:flex;justify-content:flex-end">
              <button type="button" class="btn btn-danger btn-xs" data-action="remove-draft-finding" data-index="${idx}">Remove Finding</button>
            </div>
          </div>`,
      )
      .join('');
  }

  function renderDrawerDynamicSlots(item) {
    const headerSlot = dom.drawerContent.querySelector('#drawer-header-slot');
    const metaSlot = dom.drawerContent.querySelector('#drawer-meta-slot');
    const descSlot = dom.drawerContent.querySelector('#drawer-desc-slot');
    const leaseSlot = dom.drawerContent.querySelector('#drawer-lease-slot');
    const statusSlot = dom.drawerContent.querySelector('#drawer-status-slot');
    const reviewsSlot = dom.drawerContent.querySelector('#drawer-reviews-slot');
    const threadSlot = dom.drawerContent.querySelector('#drawer-thread-slot');

    const authorModel = classifyModel(item.author_model, item.author_id);
    const checks = normalizeChecksStatus(item.checks_status);
    const prUrl = item.pr_url ? sanitizeUrl(item.pr_url) : null;
    const lease = item.lease_expires_at ? formatDurationRemaining(item.lease_expires_at) : null;
    const activeLease = Boolean(item.assignee_id && (!lease || !lease.expired));
    const itemChannel = `item:${item.id}`;
    const itemMessages = state.messages.filter((m) => m.channel === itemChannel);

    if (headerSlot) {
      headerSlot.innerHTML = `
        <div>
          <div class="card-meta-row">
            <span class="pill pill-priority-${escapeHtml(item.priority || 'P2')}">${escapeHtml(item.priority || 'P2')}</span>
            <span class="pill pill-kind">${escapeHtml(item.kind || 'task')}</span>
            <span class="pill pill-status-${escapeHtml(item.status)}">${escapeHtml(formatStatusLabel(item.status))}</span>
            ${item.external_id ? `<span class="mono muted-text">${escapeHtml(item.external_id)}</span>` : ''}
          </div>
          <h2 id="drawer-title" class="drawer-title">${escapeHtml(item.title)}</h2>
        </div>
        <button type="button" class="btn btn-ghost btn-sm" data-action="close-drawer" aria-label="Close detail drawer">&times;</button>`;
    }

    if (metaSlot) {
      metaSlot.innerHTML = `
        <div class="meta-cell">
          <span class="meta-cell-label">Author</span>
          <span class="meta-cell-val">
            <span>@${escapeHtml(item.author_id)}</span>
            <span class="pill pill-model-${escapeHtml(authorModel.tone)}">${escapeHtml(authorModel.label)}</span>
          </span>
        </div>
        <div class="meta-cell">
          <span class="meta-cell-label">Branch</span>
          <span class="meta-cell-val mono">
            ${
              item.branch
                ? `<span>${escapeHtml(item.branch)}</span><button type="button" class="codepath-copy-btn" data-action="copy-text" data-copy="${escapeHtml(item.branch)}" title="Copy branch">&#10697;</button>`
                : '<span class="muted-text">—</span>'
            }
          </span>
        </div>
        <div class="meta-cell">
          <span class="meta-cell-label">HEAD SHA</span>
          <span class="meta-cell-val mono tabular">
            ${
              item.head_sha
                ? `<span title="${escapeHtml(item.head_sha)}">${escapeHtml(shortSha(item.head_sha))}</span><button type="button" class="codepath-copy-btn" data-action="copy-text" data-copy="${escapeHtml(item.head_sha)}" title="Copy full SHA">&#10697;</button>`
                : '<span class="muted-text">—</span>'
            }
          </span>
        </div>
        <div class="meta-cell">
          <span class="meta-cell-label">Pull Request &amp; Checks</span>
          <span class="meta-cell-val">
            ${
              item.pr_number
                ? (prUrl
                    ? `<a href="${escapeHtml(prUrl)}" target="_blank" rel="noopener noreferrer" class="mono tabular">PR #${item.pr_number} ↗</a>`
                    : `<span class="mono tabular">PR #${item.pr_number}</span>`)
                : '<span class="muted-text">No PR</span>'
            }
            ${checks ? `<span class="pill pill-checks-${escapeHtml(checks.tone)}">${escapeHtml(checks.label)}</span>` : ''}
          </span>
        </div>`;
    }

    if (descSlot) {
      if (item.description) {
        descSlot.classList.remove('hidden');
        descSlot.innerHTML = formatRichText(item.description);
      } else {
        descSlot.classList.add('hidden');
        descSlot.innerHTML = '';
      }
    }

    if (leaseSlot) {
      leaseSlot.innerHTML = activeLease
        ? `<div>
            <div><strong>Claimed by @${escapeHtml(item.assignee_id)}</strong></div>
            <div class="muted-text">
              ${item.lease_expires_at ? `Lease expires in <span class="mono tabular" data-countdown-iso="${escapeHtml(item.lease_expires_at)}">${escapeHtml(lease?.text || '')}</span>` : 'Active lease'}
              ${item.lease_note ? ` · ${escapeHtml(item.lease_note)}` : ''}
            </div>
          </div>
          <button type="button" class="btn btn-danger btn-sm" data-action="release-item-lease" data-item-id="${escapeHtml(item.id)}">Release Lease</button>`
        : `<div>
            <div><strong>Unclaimed</strong></div>
            <div class="muted-text">Available for an agent or operator to claim atomically.</div>
          </div>
          <button type="button" class="btn btn-secondary btn-sm" data-action="claim-item-lease" data-item-id="${escapeHtml(item.id)}">Claim as @${escapeHtml(state.operatorId)}</button>`;
    }

    if (statusSlot) {
      statusSlot.innerHTML = ALL_STATUSES.map(
        (s) => `
          <button type="button" class="status-move-btn${item.status === s.status ? ' current' : ''}" data-action="move-item-status" data-item-id="${escapeHtml(item.id)}" data-status="${escapeHtml(s.status)}">
            ${escapeHtml(s.label)}
          </button>`,
      ).join('');
    }

    if (reviewsSlot) {
      reviewsSlot.innerHTML = renderDrawerReviewsHtml(item);
    }

    if (threadSlot) {
      threadSlot.innerHTML = itemMessages.length > 0
        ? itemMessages.map(renderMessageHtml).join('')
        : '<div class="empty-state">No item thread comments yet.</div>';
    }
  }

  function renderDrawer(preserveForms = false) {
    if (!dom.itemDrawer || !dom.drawerBackdrop || !dom.drawerContent) return;
    const item = state.items.find((i) => i.id === state.selectedItemId);
    if (!state.drawerOpen || !item) {
      dom.itemDrawer.classList.remove('open');
      dom.itemDrawer.setAttribute('aria-hidden', 'true');
      dom.drawerBackdrop.classList.add('hidden');
      return;
    }

    dom.drawerBackdrop.classList.remove('hidden');
    dom.itemDrawer.classList.add('open');
    dom.itemDrawer.setAttribute('aria-hidden', 'false');

    if (preserveForms && dom.drawerContent.dataset.itemId === item.id) {
      renderDrawerDynamicSlots(item);
      return;
    }

    drawerReviewFindings = [];
    dom.drawerContent.dataset.itemId = item.id;
    dom.drawerContent.innerHTML = `
      <div id="drawer-header-slot" class="drawer-header"></div>
      <div class="drawer-body">
        <div class="drawer-section">
          <div class="section-heading"><span>Details &amp; Git</span></div>
          <div id="drawer-meta-slot" class="meta-grid"></div>
          <div id="drawer-desc-slot" class="thread-op-body hidden"></div>
        </div>

        <div class="drawer-section">
          <div class="section-heading"><span>Atomic Lease</span></div>
          <div id="drawer-lease-slot" class="lease-box"></div>
        </div>

        <div class="drawer-section">
          <div class="section-heading"><span>Status Quick-Mover</span></div>
          <div id="drawer-status-slot" class="status-mover"></div>
        </div>

        <div class="drawer-section" id="drawer-reviews-section">
          <div class="section-heading">
            <span>Structured Reviews &amp; Findings</span>
            <button type="button" class="btn btn-ghost btn-xs" data-action="refresh-item-details" data-item-id="${escapeHtml(item.id)}">Refresh</button>
          </div>
          <div id="drawer-reviews-slot" class="finding-list"></div>

          <form id="drawer-review-form" class="review-form" data-action="submit-item-review" data-item-id="${escapeHtml(item.id)}">
            <div class="section-heading"><span>Submit Review (Human Override as @${escapeHtml(state.operatorId)})</span></div>
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="review-verdict-select">Verdict</label>
                <select id="review-verdict-select" name="verdict" class="select-control">
                  <option value="approved">Approved</option>
                  <option value="changes_requested">Changes Requested</option>
                  <option value="commented">Commented</option>
                </select>
              </div>
              <div class="form-field">
                <label class="form-label" for="review-head-sha">Reviewed HEAD SHA</label>
                <input id="review-head-sha" name="head_sha" type="text" class="text-input mono" value="${escapeHtml(item.head_sha || 'HEAD')}" required>
              </div>
            </div>
            <div class="form-field">
              <label class="form-label" for="review-summary-input">Summary</label>
              <textarea id="review-summary-input" name="summary" class="textarea-input" rows="2" placeholder="Concise verdict summary..." required></textarea>
            </div>
            <div id="draft-findings-list" class="finding-list"></div>
            <div style="display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:8px">
              <div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap">
                <button type="button" class="btn btn-secondary btn-xs" data-action="add-draft-finding">+ Add Finding</button>
                ${
                  item.pr_number
                    ? `<label class="checkbox-label"><input type="checkbox" name="post_to_github" checked><span>Mirror to GitHub PR #${item.pr_number}</span></label>`
                    : ''
                }
              </div>
              <button type="submit" class="btn btn-primary btn-sm">Submit Review</button>
            </div>
          </form>
        </div>

        <div class="drawer-section">
          <div class="section-heading"><span>Item Thread (item:${escapeHtml(item.id.slice(0, 8))})</span></div>
          <div id="drawer-thread-slot" class="finding-list"></div>
          <form class="composer" data-action="submit-item-thread-reply" data-item-id="${escapeHtml(item.id)}">
            <div class="composer-row">
              <textarea name="body" class="textarea-input composer-textarea" rows="2" placeholder="Reply on this item as @${escapeHtml(state.operatorId)}..."></textarea>
              <button type="submit" class="btn btn-primary composer-send-btn">Post</button>
            </div>
          </form>
        </div>
      </div>`;

    renderDrawerDynamicSlots(item);
  }

  // --------------------------------------------------------------------------
  // Modals (Auth, Project, New Item, Acquire Lock, Connect MCP, New Thread)
  // --------------------------------------------------------------------------

  function closeModal() {
    state.activeModal = null;
    dom.modalBackdrop?.classList.add('hidden');
    dom.modalRoot?.classList.add('hidden');
    if (dom.modalRoot) dom.modalRoot.innerHTML = '';
  }

  function openModal(name, html) {
    state.activeModal = name;
    if (dom.modalRoot) {
      dom.modalRoot.innerHTML = html;
      dom.modalRoot.classList.remove('hidden');
    }
    dom.modalBackdrop?.classList.remove('hidden');
    const firstInput = dom.modalRoot?.querySelector('input:not([type="hidden"]), textarea, select');
    if (firstInput) firstInput.focus();
  }

  function openAuthModal(notice = '') {
    openModal(
      'auth',
      `<div class="modal-dialog">
        <div class="modal-header">
          <h2 id="modal-title" class="modal-title">Token Authentication</h2>
          <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">&times;</button>
        </div>
        <form data-action="submit-auth-token">
          <div class="modal-body">
            ${notice ? `<div class="finding-detail">${escapeHtml(notice)}</div>` : ''}
            <div class="form-field">
              <label class="form-label" for="auth-token-input">Bearer Token (stored in sessionStorage only)</label>
              <input id="auth-token-input" name="token" type="password" class="text-input mono" value="${escapeHtml(state.token)}" placeholder="brg_..." autocomplete="off">
            </div>
            <p class="muted-text" style="margin:0">
              Sent via <code class="inline-code">Authorization: Bearer &lt;token&gt;</code> on all REST calls and the live <code class="inline-code">/api/events</code> SSE stream. Cleared automatically when this browser tab closes.
            </p>
          </div>
          <div class="modal-footer">
            ${state.token ? '<button type="button" class="btn btn-danger btn-sm" data-action="clear-auth-token">Clear Token</button>' : ''}
            <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">Cancel</button>
            <button type="submit" class="btn btn-primary btn-sm">Unlock &amp; Connect</button>
          </div>
        </form>
      </div>`,
    );
  }

  function openProjectModal(existing = null) {
    const isEdit = Boolean(existing);
    openModal(
      'project',
      `<div class="modal-dialog">
        <div class="modal-header">
          <h2 id="modal-title" class="modal-title">${isEdit ? 'Edit Project Context' : 'Create Project'}</h2>
          <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">&times;</button>
        </div>
        <form data-action="submit-project-form">
          <div class="modal-body">
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="proj-name">Display Name</label>
                <input id="proj-name" name="name" type="text" class="text-input" value="${escapeHtml(existing?.name || '')}" placeholder="Orbit" required>
              </div>
              <div class="form-field">
                <label class="form-label" for="proj-slug">Slug</label>
                <input id="proj-slug" name="slug" type="text" class="text-input mono" value="${escapeHtml(existing?.slug || '')}" placeholder="orbit"${isEdit ? ' readonly' : ''} required>
              </div>
            </div>
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="proj-repo">GitHub Repo (owner/repo, optional)</label>
                <input id="proj-repo" name="repo" type="text" class="text-input mono" value="${escapeHtml(existing?.repo || '')}" placeholder="acme/my-app">
              </div>
              <div class="form-field">
                <label class="form-label" for="proj-branch">Default Branch</label>
                <input id="proj-branch" name="default_branch" type="text" class="text-input mono" value="${escapeHtml(existing?.default_branch || 'main')}">
              </div>
            </div>
            <div class="form-field">
              <label class="form-label" for="proj-discord-channel">Discord Channel ID (optional, overrides global bridge channel)</label>
              <input id="proj-discord-channel" name="discord_channel_id" type="text" class="text-input mono" value="${escapeHtml(existing?.discord_channel_id || '')}" placeholder="123456789012345678">
            </div>
            <div class="form-field">
              <label class="form-label" for="proj-goal">Project Goal</label>
              <textarea id="proj-goal" name="goal" class="textarea-input" rows="2" placeholder="Mission statement or active milestone objective...">${escapeHtml(existing?.goal || '')}</textarea>
            </div>
            <div class="form-field">
              <label class="form-label" for="proj-codepaths">Codepaths / Repo URLs (one per line)</label>
              <textarea id="proj-codepaths" name="codepaths" class="textarea-input mono" rows="3" placeholder="/path/to/my-app&#10;https://github.com/acme/my-app">${escapeHtml((existing?.codepaths || []).join('\n'))}</textarea>
            </div>
            <div class="form-field">
              <label class="form-label" for="proj-conventions">Agent Conventions &amp; Rules</label>
              <textarea id="proj-conventions" name="conventions" class="textarea-input" rows="3" placeholder="Build in dev.sh, cross-model review before merge, never push main directly...">${escapeHtml(existing?.conventions || '')}</textarea>
            </div>
          </div>
          <div class="modal-footer">
            <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">Cancel</button>
            <button type="submit" class="btn btn-primary btn-sm">${isEdit ? 'Save Context' : 'Create Project'}</button>
          </div>
        </form>
      </div>`,
    );
  }

  function openNewItemModal() {
    if (!state.activeProjectSlug) {
      toast('Create or select a project first', 'warning');
      openProjectModal();
      return;
    }
    openModal(
      'new-item',
      `<div class="modal-dialog">
        <div class="modal-header">
          <h2 id="modal-title" class="modal-title">New Work Item (${escapeHtml(state.activeProjectSlug)})</h2>
          <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">&times;</button>
        </div>
        <form data-action="submit-new-item">
          <div class="modal-body">
            <div class="form-field">
              <label class="form-label" for="item-title">Title</label>
              <input id="item-title" name="title" type="text" class="text-input" placeholder="P7.125: Fix order reconciliation edge case" required>
            </div>
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="item-kind">Kind</label>
                <select id="item-kind" name="kind" class="select-control">
                  <option value="task">Task</option>
                  <option value="pr">PR</option>
                  <option value="bug">Bug</option>
                  <option value="design">Design</option>
                  <option value="discussion">Discussion</option>
                </select>
              </div>
              <div class="form-field">
                <label class="form-label" for="item-priority">Priority</label>
                <select id="item-priority" name="priority" class="select-control">
                  <option value="P0">P0 (Critical)</option>
                  <option value="P1">P1 (High)</option>
                  <option value="P2" selected>P2 (Normal)</option>
                  <option value="P3">P3 (Low)</option>
                </select>
              </div>
              <div class="form-field">
                <label class="form-label" for="item-status">Initial Status</label>
                <select id="item-status" name="status" class="select-control">
                  <option value="ready" selected>Ready</option>
                  <option value="backlog">Backlog</option>
                  <option value="in_progress">In Progress</option>
                  <option value="in_review">In Review</option>
                </select>
              </div>
            </div>
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="item-ext-id">External ID (optional)</label>
                <input id="item-ext-id" name="external_id" type="text" class="text-input mono" placeholder="P7.125">
              </div>
              <div class="form-field">
                <label class="form-label" for="item-branch">Branch (optional)</label>
                <input id="item-branch" name="branch" type="text" class="text-input mono" placeholder="task/p7-125-fix">
              </div>
            </div>
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="item-pr-number">PR # (optional)</label>
                <input id="item-pr-number" name="pr_number" type="number" min="1" class="text-input mono" placeholder="1520">
              </div>
              <div class="form-field">
                <label class="form-label" for="item-head-sha">HEAD SHA (optional)</label>
                <input id="item-head-sha" name="head_sha" type="text" class="text-input mono" placeholder="a1b2c3d">
              </div>
            </div>
            <div class="form-field">
              <label class="form-label" for="item-pr-url">PR URL (optional)</label>
              <input id="item-pr-url" name="pr_url" type="url" class="text-input mono" placeholder="https://github.com/owner/repo/pull/1520">
            </div>
            <div class="form-field">
              <label class="form-label" for="item-desc">Description</label>
              <textarea id="item-desc" name="description" class="textarea-input" rows="3" placeholder="Scope, acceptance criteria, or review context..."></textarea>
            </div>
          </div>
          <div class="modal-footer">
            <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">Cancel</button>
            <button type="submit" class="btn btn-primary btn-sm">Create Item</button>
          </div>
        </form>
      </div>`,
    );
  }

  function openLockModal() {
    if (!state.activeProjectSlug) {
      toast('Create or select a project first', 'warning');
      return;
    }
    openModal(
      'lock',
      `<div class="modal-dialog">
        <div class="modal-header">
          <h2 id="modal-title" class="modal-title">Acquire Resource Lock</h2>
          <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">&times;</button>
        </div>
        <form data-action="submit-lock-form">
          <div class="modal-body">
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="lock-resource-input">Resource Name</label>
                <input id="lock-resource-input" name="resource" type="text" class="text-input mono" value="main-merge" required>
              </div>
              <div class="form-field">
                <label class="form-label" for="lock-ttl-input">TTL (seconds)</label>
                <input id="lock-ttl-input" name="ttl_secs" type="number" min="30" max="86400" class="text-input mono" value="900" required>
              </div>
            </div>
            <div class="form-field">
              <label class="form-label" for="lock-reason-input">Reason (optional)</label>
              <input id="lock-reason-input" name="reason" type="text" class="text-input" placeholder="Merging PR #1525 and running presubmit">
            </div>
            <label class="checkbox-label">
              <input type="checkbox" name="force">
              <span>Force takeover if currently held by another agent</span>
            </label>
          </div>
          <div class="modal-footer">
            <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">Cancel</button>
            <button type="submit" class="btn btn-primary btn-sm">Acquire Lock</button>
          </div>
        </form>
      </div>`,
    );
  }

  function openNewThreadModal() {
    if (!state.activeProjectSlug) {
      toast('Create or select a project first', 'warning');
      openProjectModal();
      return;
    }
    openModal(
      'new-thread',
      `<div class="modal-dialog">
        <div class="modal-header">
          <h2 id="modal-title" class="modal-title">New Forum Thread (${escapeHtml(state.activeProjectSlug)})</h2>
          <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">&times;</button>
        </div>
        <form data-action="submit-new-thread">
          <div class="modal-body">
            <div class="form-field">
              <label class="form-label" for="thread-title-input">Title</label>
              <input id="thread-title-input" name="title" type="text" class="text-input" placeholder="RFC: Split-aware parts reconciliation" required>
            </div>
            <div class="form-row">
              <div class="form-field">
                <label class="form-label" for="thread-category-input">Category</label>
                <select id="thread-category-input" name="category" class="select-control">
                  <option value="general">general</option>
                  <option value="architecture">architecture</option>
                  <option value="rfcs">rfcs</option>
                  <option value="incidents">incidents</option>
                </select>
              </div>
              <div class="form-field">
                <label class="form-label" for="thread-tags-input">Tags (comma separated)</label>
                <input id="thread-tags-input" name="tags" type="text" class="text-input" placeholder="oms, design, p0">
              </div>
            </div>
            <div class="form-field">
              <label class="form-label" for="thread-body-input">Opening Post</label>
              <textarea id="thread-body-input" name="body" class="textarea-input" rows="5" placeholder="Context, options considered, open questions... (@mention agents to notify)" required></textarea>
            </div>
            <label class="checkbox-label">
              <input type="checkbox" name="pinned">
              <span>Pin thread to top of forum</span>
            </label>
          </div>
          <div class="modal-footer">
            <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">Cancel</button>
            <button type="submit" class="btn btn-primary btn-sm">Create Thread</button>
          </div>
        </form>
      </div>`,
    );
  }

  function renderMcpModalContent() {
    const snippets = state.mcpSnippets || buildFallbackConfigSnippets(window.location.origin, state.activeProjectSlug);
    const activeId = state.activeSnippetId || snippets[0]?.id;
    const current = snippets.find((s) => s.id === activeId) || snippets[0];

    openModal(
      'mcp',
      `<div class="modal-dialog modal-wide">
        <div class="modal-header">
          <h2 id="modal-title" class="modal-title">&#9889; Connect MCP Clients &amp; Tunnels</h2>
          <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">&times;</button>
        </div>
        <div class="modal-body">
          <div class="snippet-tabs">
            ${snippets
              .map(
                (s) =>
                  `<button type="button" class="filter-pill-btn${s.id === current.id ? ' active' : ''}" data-action="select-mcp-snippet" data-snippet-id="${escapeHtml(s.id)}">${escapeHtml(s.title)}</button>`,
              )
              .join('')}
          </div>
          ${current.description ? `<p class="muted-text" style="margin:0">${escapeHtml(current.description)}</p>` : ''}
          <div class="snippet-pre-wrap">
            <pre class="snippet-pre"><code>${escapeHtml(current.code)}</code></pre>
          </div>
        </div>
        <div class="modal-footer">
          <button type="button" class="btn btn-secondary btn-sm" data-action="copy-text" data-copy="${escapeHtml(current.code)}">Copy Snippet</button>
          <button type="button" class="btn btn-primary btn-sm" data-action="close-modal">Done</button>
        </div>
      </div>`,
    );
  }

  async function openMcpModal() {
    try {
      const raw = await api.getConfigSnippets(state.activeProjectSlug);
      state.mcpSnippets = normalizeConfigSnippets(raw, window.location.origin, state.activeProjectSlug);
    } catch {
      state.mcpSnippets = buildFallbackConfigSnippets(window.location.origin, state.activeProjectSlug);
    }
    state.activeSnippetId = state.mcpSnippets[0]?.id || null;
    renderMcpModalContent();
  }

  // --------------------------------------------------------------------------
  // Tab Counters & Full Render Orchestrator
  // --------------------------------------------------------------------------

  function renderTabCounts() {
    const projItems = state.items.filter(
      (i) => !state.activeProjectSlug || i.project_slug === state.activeProjectSlug,
    );
    const reviewNeeded = filterReviewQueueItems(
      state.items,
      state.reviewsByItem,
      { mode: 'needs_review', reviewerFamily: state.reviewFilters.reviewerFamily },
      state.activeProjectSlug,
      state.reviewQueueIds,
    ).length;
    const totalUnread = Object.values(state.unreadByChannel).reduce((acc, n) => acc + (Number(n) || 0), 0);
    const projThreads = state.threads.filter(
      (t) => !state.activeProjectSlug || t.project_slug === state.activeProjectSlug,
    ).length;

    if (dom.tabCounts.kanban) dom.tabCounts.kanban.textContent = String(projItems.length);
    if (dom.tabCounts.reviews) dom.tabCounts.reviews.textContent = String(reviewNeeded);
    if (dom.tabCounts.channels) dom.tabCounts.channels.textContent = totalUnread > 0 ? `${totalUnread} new` : String(
      state.messages.filter((m) => !m.channel.startsWith('item:') && !m.channel.startsWith('thread:') && (!state.activeProjectSlug || m.project_slug === state.activeProjectSlug)).length,
    );
    if (dom.tabCounts.forum) dom.tabCounts.forum.textContent = String(projThreads);
  }

  function renderAll({ preserveDrawerForms = true, preserveForumComposer = true } = {}) {
    renderProjectSelector();
    renderProjectContextBar();
    renderSeqReadout();
    renderAuthButton();
    renderBridgeIndicators();
    renderOpsStrip();
    renderTabCounts();
    renderKanban();
    renderReviewQueue();
    renderChannels(false);
    renderForumList();
    renderForumThreadDetail(preserveForumComposer);
    if (state.drawerOpen) {
      renderDrawer(preserveDrawerForms);
    }
  }

  function switchTab(tab) {
    state.activeTab = tab;
    const tabs = ['kanban', 'reviews', 'channels', 'forum'];
    for (const name of tabs) {
      const btn = document.getElementById(`tab-btn-${name}`);
      const panel = document.getElementById(`view-${name}`);
      const active = name === tab;
      btn?.classList.toggle('active', active);
      btn?.setAttribute('aria-selected', active ? 'true' : 'false');
      if (panel) {
        panel.classList.toggle('active', active);
        panel.hidden = !active;
      }
    }

    if (tab === 'channels') {
      state.unreadByChannel[state.activeChannel] = 0;
      renderTabCounts();
      renderChannels(true);
    } else if (tab === 'reviews') {
      refreshReviewQueue();
    } else if (tab === 'forum') {
      refreshThreads();
    }
  }

  // --------------------------------------------------------------------------
  // Data Loading & Live SSE Connection
  // --------------------------------------------------------------------------

  function ingestReviewsCollection(reviewsPayload) {
    if (!reviewsPayload) return;
    if (Array.isArray(reviewsPayload)) {
      const grouped = { ...state.reviewsByItem };
      for (const rev of reviewsPayload) {
        if (!rev || !rev.item_id) continue;
        grouped[rev.item_id] = upsertByKey(grouped[rev.item_id] || [], rev, 'id');
      }
      state.reviewsByItem = grouped;
    } else if (typeof reviewsPayload === 'object') {
      const grouped = { ...state.reviewsByItem };
      for (const [itemId, list] of Object.entries(reviewsPayload)) {
        if (Array.isArray(list)) {
          grouped[itemId] = list;
        }
      }
      state.reviewsByItem = grouped;
    }
  }

  function applyBridgesPayload(bridges) {
    if (!bridges || typeof bridges !== 'object') return;
    state.bridges = {
      github: { ...state.bridges.github, ...(bridges.github || {}) },
      discord: { ...state.bridges.discord, ...(bridges.discord || {}) },
    };
    if (dom.composerMirrorDiscord && state.bridges.discord.enabled) {
      dom.composerMirrorDiscord.checked = true;
    }
  }

  async function loadFallbackData(projectSlug) {
    const [projectsRes, agentsRes, itemsRes, locksRes, messagesRes, threadsRes, bridgesRes] =
      await Promise.allSettled([
        api.listProjects(),
        api.listAgents(),
        api.listItems(projectSlug),
        api.listLocks(projectSlug),
        api.listMessages({ project: projectSlug, limit: 200 }),
        api.listThreads({ project: projectSlug }),
        api.getBridgesStatus(),
      ]);

    if (projectsRes.status === 'fulfilled') {
      state.projects = extractArray(projectsRes.value, 'projects');
    }
    if (!state.activeProjectSlug && state.projects.length > 0) {
      state.activeProjectSlug = state.projects[0].slug;
    }
    if (agentsRes.status === 'fulfilled') {
      state.agents = extractArray(agentsRes.value, 'agents');
    }
    if (itemsRes.status === 'fulfilled') {
      state.items = extractArray(itemsRes.value, 'items');
    }
    if (locksRes.status === 'fulfilled') {
      state.locks = extractArray(locksRes.value, 'locks');
    }
    if (messagesRes.status === 'fulfilled') {
      state.messages = mergeMessages([], extractArray(messagesRes.value, 'messages'));
    }
    if (threadsRes.status === 'fulfilled') {
      state.threads = extractArray(threadsRes.value, 'threads');
    }
    if (bridgesRes.status === 'fulfilled') {
      applyBridgesPayload(bridgesRes.value);
    }
  }

  async function hydrateActiveReviews() {
    const candidates = state.items
      .filter(
        (i) =>
          (!state.activeProjectSlug || i.project_slug === state.activeProjectSlug) &&
          (i.status === 'in_review' || i.status === 'changes_requested' || i.status === 'approved') &&
          state.reviewsByItem[i.id] === undefined,
      )
      .slice(0, 15);
    if (candidates.length === 0) return;

    const batchSize = 4;
    let updated = false;
    for (let i = 0; i < candidates.length; i += batchSize) {
      const slice = candidates.slice(i, i + batchSize);
      const settled = await Promise.allSettled(
        slice.map(async (item) => {
          const res = await api.listReviews(item.id);
          return [item.id, extractArray(res, 'reviews')];
        }),
      );
      for (const entry of settled) {
        if (entry.status === 'fulfilled') {
          const [id, list] = entry.value;
          state.reviewsByItem = { ...state.reviewsByItem, [id]: list };
          updated = true;
        }
      }
    }
    if (updated) {
      renderTabCounts();
      renderKanban();
      renderReviewQueue();
      if (state.drawerOpen) renderDrawer(true);
    }
  }

  async function bootstrap(preferredProject = state.activeProjectSlug) {
    try {
      const data = await api.getBootstrap(preferredProject || undefined);
      if (data && typeof data === 'object') {
        state.projects = extractArray(data.projects, 'projects');
        state.agents = extractArray(data.agents, 'agents');
        state.items = extractArray(data.items, 'items');
        state.locks = extractArray(data.locks, 'locks');
        state.messages = mergeMessages([], extractArray(data.messages, 'messages'));
        if (data.threads !== undefined) {
          state.threads = extractArray(data.threads, 'threads');
        }
        ingestReviewsCollection(data.reviews || data.reviews_by_item);
        applyBridgesPayload(data.bridges);
        if (data.auth && typeof data.auth === 'object') {
          state.authRequired = Boolean(data.auth.required);
          state.devNoAuth = Boolean(data.auth.dev_no_auth);
        }

        const resolvedProject =
          data.active_project ||
          (preferredProject && state.projects.some((p) => p.slug === preferredProject) ? preferredProject : '') ||
          state.projects[0]?.slug ||
          '';
        state.activeProjectSlug = resolvedProject;
        try {
          if (resolvedProject) localStorage.setItem(STORAGE_KEYS.PROJECT, resolvedProject);
        } catch {
          // ignore
        }

        const maxMsgSeq = state.messages.reduce((m, msg) => Math.max(m, Number(msg.seq) || 0), 0);
        state.latestSeq = Math.max(state.latestSeq, Number(data.latest_seq || 0), maxMsgSeq);

        // If bootstrap didn't include threads, load them in parallel quietly
        if (data.threads === undefined && state.activeProjectSlug) {
          api.listThreads({ project: state.activeProjectSlug })
            .then((res) => {
              state.threads = extractArray(res, 'threads');
              renderTabCounts();
              renderForumList();
            })
            .catch(() => {});
        }
      }
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        return;
      }
      if (err instanceof ApiError && (err.status === 404 || err.status === 405 || err.status === 501)) {
        await loadFallbackData(preferredProject);
      } else {
        toast(`Failed to load workspace: ${err.message}`, 'error');
      }
    }

    const maxSeq = state.messages.reduce((acc, m) => Math.max(acc, Number(m.seq) || 0), 0);
    state.latestSeq = Math.max(state.latestSeq, maxSeq);
    renderAll({ preserveDrawerForms: false, preserveForumComposer: false });
    if (!ssePausedForAuth) {
      hydrateActiveReviews();
    }
  }

  async function refreshReviewQueue() {
    if (!state.activeProjectSlug) return;
    try {
      const fam = state.reviewFilters.reviewerFamily;
      const params = {
        project: state.activeProjectSlug,
        ...(fam !== 'all' && fam !== 'human' ? { reviewer_model: fam, prefer_cross_model: 'true' } : {}),
      };
      const res = await api.getReviewQueue(params);
      const list = extractArray(res, 'items');
      for (const item of list) {
        state.items = upsertByKey(state.items, item, 'id');
      }
      state.reviewQueueIds = list.map((i) => i.id);
      renderTabCounts();
      renderReviewQueue();
    } catch (err) {
      if (!(err instanceof ApiError && err.status === 401)) {
        // Fallback silently to local queue filter
        state.reviewQueueIds = null;
        renderReviewQueue();
      }
    }
  }

  async function refreshThreads() {
    if (!state.activeProjectSlug) return;
    try {
      const res = await api.listThreads({
        project: state.activeProjectSlug,
        category: state.forumFilters.category !== 'all' ? state.forumFilters.category : undefined,
      });
      state.threads = extractArray(res, 'threads');
      renderTabCounts();
      renderForumList();
      renderForumThreadDetail(true);
    } catch (err) {
      if (!(err instanceof ApiError && err.status === 401)) {
        toast(`Could not load forum threads: ${err.message}`, 'error');
      }
    }
  }

  async function loadThreadDetails(threadId) {
    state.selectedThreadId = threadId;
    renderForumList();
    renderForumThreadDetail(false);
    try {
      const [threadRes, msgsRes] = await Promise.allSettled([
        api.getThread(threadId),
        api.listMessages({
          project: state.activeProjectSlug,
          channel: `thread:${threadId}`,
          limit: 200,
        }),
      ]);
      if (threadRes.status === 'fulfilled' && threadRes.value) {
        const val = threadRes.value;
        const threadObj = val.thread || val;
        if (threadObj && threadObj.id) {
          state.threads = upsertByKey(state.threads, threadObj, 'id');
        }
        if (Array.isArray(val.replies)) {
          state.messages = mergeMessages(state.messages, val.replies);
        }
      }
      if (msgsRes.status === 'fulfilled') {
        state.messages = mergeMessages(state.messages, extractArray(msgsRes.value, 'messages'));
      }
      renderForumList();
      renderForumThreadDetail(true);
    } catch {
      // handled per-settled
    }
  }

  async function openItemDrawer(itemId, focusReview = false) {
    state.selectedItemId = itemId;
    state.drawerOpen = true;
    renderKanban();
    renderDrawer(false);

    if (focusReview) {
      setTimeout(() => {
        const reviewSec = dom.drawerContent?.querySelector('#review-summary-input');
        reviewSec?.scrollIntoView({ behavior: 'smooth', block: 'center' });
        reviewSec?.focus();
      }, 80);
    }

    await refreshItemDetails(itemId);
  }

  async function refreshItemDetails(itemId) {
    const [revRes, msgRes] = await Promise.allSettled([
      api.listReviews(itemId),
      api.listMessages({
        project: state.activeProjectSlug,
        channel: `item:${itemId}`,
        limit: 200,
      }),
    ]);

    if (revRes.status === 'fulfilled') {
      const reviews = extractArray(revRes.value, 'reviews');
      state.reviewsByItem = { ...state.reviewsByItem, [itemId]: reviews };
    }
    if (msgRes.status === 'fulfilled') {
      const msgs = extractArray(msgRes.value, 'messages');
      state.messages = mergeMessages(state.messages, msgs);
    }
    renderKanban();
    renderReviewQueue();
    if (state.drawerOpen && state.selectedItemId === itemId) {
      renderDrawer(true);
    }
  }

  function closeDrawer() {
    state.drawerOpen = false;
    state.selectedItemId = null;
    renderDrawer(false);
    renderKanban();
  }

  function stopSse() {
    if (sseReconnectTimer) {
      clearTimeout(sseReconnectTimer);
      sseReconnectTimer = null;
    }
    if (sseAbortController) {
      sseAbortController.abort();
      sseAbortController = null;
    }
  }

  function scheduleSseReconnect() {
    if (ssePausedForAuth) return;
    if (sseReconnectTimer) clearTimeout(sseReconnectTimer);
    const delay = computeReconnectDelay(sseAttempt, Math.random());
    sseAttempt += 1;
    setSseStatus('connecting', `Retry ${Math.ceil(delay / 1000)}s`);
    sseReconnectTimer = setTimeout(() => {
      connectSse();
    }, delay);
  }

  async function connectSse() {
    stopSse();
    if (ssePausedForAuth) return;

    const controller = new AbortController();
    sseAbortController = controller;
    setSseStatus('connecting', 'Connecting');

    const params = new URLSearchParams();
    if (state.activeProjectSlug) params.set('project', state.activeProjectSlug);
    if (state.latestSeq > 0) params.set('since', String(state.latestSeq));
    const url = `/api/events${params.toString() ? `?${params.toString()}` : ''}`;

    const headers = { Accept: 'text/event-stream' };
    if (state.token) {
      headers.Authorization = `Bearer ${state.token}`;
    }

    try {
      const res = await fetch(url, {
        method: 'GET',
        headers,
        signal: controller.signal,
        cache: 'no-store',
      });

      if (res.status === 401) {
        handleUnauthorized();
        return;
      }
      if (!res.ok || !res.body) {
        throw new Error(`SSE HTTP ${res.status}`);
      }

      sseAttempt = 0;
      setSseStatus('live', 'Live');

      const parser = new SseParser((frame) => {
        const event = normalizeHubEvent(frame);
        if (!event) return;
        const result = applyHubEvent(state, event);
        if (!result.changed) return;

        renderSeqReadout();
        renderTabCounts();

        if (result.kind === 'agent_updated' || result.kind === 'lock_changed' || result.kind === 'item_updated') {
          renderOpsStrip();
        }
        if (result.kind === 'item_updated' || result.kind === 'review_submitted') {
          renderKanban();
          renderReviewQueue();
          if (state.drawerOpen) {
            renderDrawer(true);
          }
        }
        if (result.kind === 'message_posted') {
          const ch = result.data.channel || '';
          if (ch.startsWith('item:')) {
            if (state.drawerOpen && state.selectedItemId === ch.slice('item:'.length)) {
              renderDrawer(true);
            }
          } else if (ch.startsWith('thread:')) {
            renderForumList();
            if (state.selectedThreadId === ch.slice('thread:'.length)) {
              renderForumThreadDetail(true);
            }
          } else {
            renderChannels(false);
          }
        }
        if (result.kind === 'thread_updated') {
          renderForumList();
          if (state.selectedThreadId === result.data.id) {
            renderForumThreadDetail(true);
          }
        }
      });

      const reader = res.body.getReader();
      const decoder = new TextDecoder('utf-8');

      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        parser.feed(decoder.decode(value, { stream: true }));
      }
      parser.flush();

      if (!controller.signal.aborted) {
        scheduleSseReconnect();
      }
    } catch (err) {
      if (controller.signal.aborted || err?.name === 'AbortError') return;
      scheduleSseReconnect();
    }
  }

  // --------------------------------------------------------------------------
  // Live 1-second Countdown Ticker (Zero DOM Clobbering)
  // --------------------------------------------------------------------------

  function tickCountdowns() {
    const now = Date.now();
    const nodes = document.querySelectorAll('[data-countdown-iso]');
    for (const node of nodes) {
      const iso = node.getAttribute('data-countdown-iso');
      if (!iso) continue;
      const info = formatDurationRemaining(iso, now);
      node.textContent = info.text;
      const leaseParent = node.closest('.lease-tag');
      if (leaseParent) {
        leaseParent.classList.toggle('lease-expired', info.expired);
        leaseParent.classList.toggle('lease-warn', !info.expired && info.warning);
      }
    }
  }

  // --------------------------------------------------------------------------
  // Delegated Event Handlers (Zero Inline JS)
  // --------------------------------------------------------------------------

  document.addEventListener('click', async (event) => {
    const target = event.target.closest('[data-action]');
    if (!target) return;

    const action = target.getAttribute('data-action');
    switch (action) {
      case 'toggle-theme':
        applyTheme(state.theme === 'dark' ? 'light' : 'dark');
        break;

      case 'open-auth-modal':
        openAuthModal();
        break;

      case 'clear-auth-token':
        state.token = '';
        try {
          sessionStorage.removeItem(STORAGE_KEYS.TOKEN);
        } catch {
          // ignore
        }
        renderAuthButton();
        closeModal();
        toast('Session token cleared', 'info');
        bootstrap();
        connectSse();
        break;

      case 'open-project-modal':
        openProjectModal(null);
        break;

      case 'edit-active-project':
        openProjectModal(getActiveProject());
        break;

      case 'toggle-project-context':
        state.contextExpanded = !state.contextExpanded;
        try {
          localStorage.setItem(STORAGE_KEYS.CONTEXT_OPEN, String(state.contextExpanded));
        } catch {
          // ignore
        }
        renderProjectContextBar();
        break;

      case 'open-new-item-modal':
        openNewItemModal();
        break;

      case 'open-lock-modal':
        openLockModal();
        break;

      case 'open-mcp-modal':
        openMcpModal();
        break;

      case 'select-mcp-snippet':
        state.activeSnippetId = target.getAttribute('data-snippet-id');
        renderMcpModalContent();
        break;

      case 'open-new-thread-modal':
        openNewThreadModal();
        break;

      case 'close-modal':
        closeModal();
        break;

      case 'close-drawer':
        closeDrawer();
        break;

      case 'reconnect-sse':
        ssePausedForAuth = false;
        sseAttempt = 0;
        connectSse();
        toast('Reconnecting live stream...', 'info', 1800);
        break;

      case 'switch-tab':
        switchTab(target.getAttribute('data-tab'));
        break;

      case 'toggle-agent-filter': {
        const agentId = target.getAttribute('data-agent-id') || '';
        state.kanbanFilters.agentId = state.kanbanFilters.agentId === agentId ? '' : agentId;
        renderOpsStrip();
        renderKanban();
        break;
      }

      case 'clear-agent-filter':
        state.kanbanFilters.agentId = '';
        renderOpsStrip();
        renderKanban();
        break;

      case 'copy-text': {
        const text = target.getAttribute('data-copy') || '';
        event.stopPropagation();
        if (text) copyToClipboard(text);
        break;
      }

      case 'sync-prs': {
        if (state.syncingPrs) return;
        state.syncingPrs = true;
        dom.syncPrsBtn?.classList.add('spinning');
        if (dom.syncPrsBtn) dom.syncPrsBtn.disabled = true;
        try {
          const res = await api.syncGitHub({
            project_slug: state.activeProjectSlug || undefined,
            pr_numbers: null,
          });
          const count = res?.synced ?? res?.updated ?? res?.created ?? (Array.isArray(res?.items) ? res.items.length : null);
          toast(
            count !== null ? `GitHub PR sync complete (${count} synced)` : 'GitHub PR sync complete',
            'success',
          );
          await bootstrap(state.activeProjectSlug);
        } catch (err) {
          toast(`PR sync failed: ${err.message}`, 'error');
        } finally {
          state.syncingPrs = false;
          dom.syncPrsBtn?.classList.remove('spinning');
          if (dom.syncPrsBtn) dom.syncPrsBtn.disabled = false;
        }
        break;
      }

      case 'force-release-lock': {
        const project = target.getAttribute('data-project');
        const resource = target.getAttribute('data-resource');
        if (!project || !resource) return;
        try {
          await api.releaseLock(project, resource, state.operatorId, true);
          state.locks = state.locks.filter((l) => !(l.project_slug === project && l.resource === resource));
          renderOpsStrip();
          toast(`Released lock "${resource}"`, 'success');
        } catch (err) {
          toast(`Failed to release lock: ${err.message}`, 'error');
        }
        break;
      }

      case 'open-item-drawer': {
        const itemId = target.getAttribute('data-item-id');
        if (itemId) openItemDrawer(itemId, false);
        break;
      }

      case 'open-item-review': {
        const itemId = target.getAttribute('data-item-id');
        if (itemId) openItemDrawer(itemId, true);
        break;
      }

      case 'refresh-item-details': {
        const itemId = target.getAttribute('data-item-id');
        if (itemId) refreshItemDetails(itemId);
        break;
      }

      case 'claim-item-lease': {
        const itemId = target.getAttribute('data-item-id');
        if (!itemId) return;
        try {
          const updated = await api.claimItem(itemId, {
            agent_id: state.operatorId,
            lease_secs: 1800,
            note: 'Claimed from Web UI',
            force: false,
          });
          if (updated && updated.id) {
            state.items = upsertByKey(state.items, updated, 'id');
            renderAll({ preserveDrawerForms: true });
          }
          toast(`Claimed item as @${state.operatorId}`, 'success');
        } catch (err) {
          toast(`Claim failed: ${err.message}`, 'error');
        }
        break;
      }

      case 'release-item-lease': {
        const itemId = target.getAttribute('data-item-id');
        if (!itemId) return;
        try {
          const updated = await api.releaseItem(itemId, {
            agent_id: state.operatorId,
            next_status: null,
            force: true,
          });
          if (updated && updated.id) {
            state.items = upsertByKey(state.items, updated, 'id');
            renderAll({ preserveDrawerForms: true });
          }
          toast('Lease released', 'success');
        } catch (err) {
          toast(`Release failed: ${err.message}`, 'error');
        }
        break;
      }

      case 'move-item-status': {
        const itemId = target.getAttribute('data-item-id');
        const nextStatus = target.getAttribute('data-status');
        if (!itemId || !nextStatus) return;
        try {
          const updated = await api.updateItem(itemId, { status: nextStatus });
          if (updated && updated.id) {
            state.items = upsertByKey(state.items, updated, 'id');
            state.reviewQueueIds = null;
            renderAll({ preserveDrawerForms: true });
          }
          toast(`Moved to ${formatStatusLabel(nextStatus)}`, 'success', 2000);
        } catch (err) {
          toast(`Status update failed: ${err.message}`, 'error');
        }
        break;
      }

      case 'add-draft-finding':
        drawerReviewFindings.push({
          severity: 'high',
          file_line: '',
          summary: '',
          trace: '',
          fix: '',
        });
        renderDrawerDraftFindings();
        break;

      case 'remove-draft-finding': {
        const idx = Number(target.getAttribute('data-index'));
        if (Number.isInteger(idx)) {
          drawerReviewFindings.splice(idx, 1);
          renderDrawerDraftFindings();
        }
        break;
      }

      case 'review-mode': {
        const mode = target.getAttribute('data-mode') || 'needs_review';
        state.reviewFilters.mode = mode;
        document.querySelectorAll('[data-action="review-mode"]').forEach((btn) => {
          btn.classList.toggle('active', btn.getAttribute('data-mode') === mode);
        });
        renderReviewQueue();
        break;
      }

      case 'refresh-review-queue':
        refreshReviewQueue();
        break;

      case 'select-channel': {
        const ch = target.getAttribute('data-channel');
        if (!ch) return;
        state.activeChannel = ch;
        state.unreadByChannel[ch] = 0;
        userScrolledFeedUp = false;
        renderTabCounts();
        renderChannels(true);
        if (state.activeProjectSlug) {
          api.listMessages({ project: state.activeProjectSlug, channel: ch, limit: 200 })
            .then((res) => {
              state.messages = mergeMessages(state.messages, extractArray(res, 'messages'));
              renderChannels(true);
            })
            .catch(() => {});
        }
        break;
      }

      case 'jump-latest-message':
        userScrolledFeedUp = false;
        renderChannels(true);
        break;

      case 'refresh-messages':
        if (state.activeProjectSlug) {
          api.listMessages({
            project: state.activeProjectSlug,
            channel: state.activeChannel,
            limit: 200,
          })
            .then((res) => {
              state.messages = mergeMessages(state.messages, extractArray(res, 'messages'));
              renderChannels(true);
            })
            .catch((err) => toast(`Refresh failed: ${err.message}`, 'error'));
        }
        break;

      case 'edit-operator-handle': {
        openModal(
          'operator',
          `<div class="modal-dialog">
            <div class="modal-header">
              <h2 id="modal-title" class="modal-title">Operator Handle</h2>
              <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">&times;</button>
            </div>
            <form data-action="submit-operator-handle">
              <div class="modal-body">
                <div class="form-field">
                  <label class="form-label" for="operator-handle-input">Handle (used for messages, claims, locks, and human reviews)</label>
                  <input id="operator-handle-input" name="handle" type="text" class="text-input mono" value="${escapeHtml(state.operatorId)}" placeholder="operator" required>
                </div>
              </div>
              <div class="modal-footer">
                <button type="button" class="btn btn-ghost btn-sm" data-action="close-modal">Cancel</button>
                <button type="submit" class="btn btn-primary btn-sm">Save Handle</button>
              </div>
            </form>
          </div>`,
        );
        break;
      }

      case 'forum-category':
        state.forumFilters.category = target.getAttribute('data-category') || 'all';
        renderForumList();
        break;

      case 'refresh-threads':
        refreshThreads();
        break;

      case 'select-thread': {
        const threadId = target.getAttribute('data-thread-id');
        if (threadId) loadThreadDetails(threadId);
        break;
      }

      case 'toggle-thread-pin': {
        const threadId = target.getAttribute('data-thread-id');
        const thread = state.threads.find((t) => t.id === threadId);
        if (!thread) return;
        try {
          const updated = await api.updateThread(threadId, { pinned: !thread.pinned });
          if (updated && updated.id) {
            state.threads = upsertByKey(state.threads, updated, 'id');
            renderForumList();
            renderForumThreadDetail(true);
          }
        } catch (err) {
          toast(`Pin update failed: ${err.message}`, 'error');
        }
        break;
      }

      case 'toggle-thread-lock': {
        const threadId = target.getAttribute('data-thread-id');
        const thread = state.threads.find((t) => t.id === threadId);
        if (!thread) return;
        try {
          const updated = await api.updateThread(threadId, { locked: !thread.locked });
          if (updated && updated.id) {
            state.threads = upsertByKey(state.threads, updated, 'id');
            renderForumList();
            renderForumThreadDetail(false);
          }
        } catch (err) {
          toast(`Lock update failed: ${err.message}`, 'error');
        }
        break;
      }

      default:
        break;
    }
  });

  // Form submissions (delegated)
  document.addEventListener('submit', async (event) => {
    const form = event.target.closest('form[data-action]');
    if (!form) return;
    event.preventDefault();

    const action = form.getAttribute('data-action');
    const fd = new FormData(form);

    switch (action) {
      case 'submit-auth-token': {
        const token = String(fd.get('token') || '').trim();
        state.token = token;
        ssePausedForAuth = false;
        try {
          if (token) {
            sessionStorage.setItem(STORAGE_KEYS.TOKEN, token);
          } else {
            sessionStorage.removeItem(STORAGE_KEYS.TOKEN);
          }
        } catch {
          // ignore
        }
        closeModal();
        renderAuthButton();
        await bootstrap(state.activeProjectSlug);
        if (!ssePausedForAuth) {
          connectSse();
          toast(token ? 'Unlocked with session token' : 'Cleared session token', 'success');
        }
        break;
      }

      case 'submit-operator-handle': {
        const cleaned = String(fd.get('handle') || '').trim().replace(/^@+/, '').toLowerCase();
        if (!cleaned) {
          toast('Handle cannot be empty', 'warning');
          return;
        }
        state.operatorId = cleaned;
        try {
          localStorage.setItem(STORAGE_KEYS.OPERATOR, cleaned);
        } catch {
          // ignore
        }
        closeModal();
        renderAll({ preserveDrawerForms: false });
        toast(`Posting as @${cleaned}`, 'success', 2000);
        break;
      }

      case 'submit-project-form': {
        const name = String(fd.get('name') || '').trim();
        const slug = slugify(String(fd.get('slug') || name));
        if (!name || !slug) {
          toast('Project name and slug are required', 'warning');
          return;
        }
        const payload = {
          slug,
          name,
          repo: String(fd.get('repo') || '').trim() || null,
          default_branch: String(fd.get('default_branch') || 'main').trim() || 'main',
          goal: String(fd.get('goal') || '').trim(),
          codepaths: parseLines(String(fd.get('codepaths') || '')),
          conventions: String(fd.get('conventions') || '').trim(),
          discord_channel_id: String(fd.get('discord_channel_id') || '').trim(),
        };
        try {
          const res = await api.upsertProject(payload);
          const proj = res?.project || res;
          if (proj && proj.slug) {
            state.projects = upsertByKey(state.projects, proj, 'slug');
            state.activeProjectSlug = proj.slug;
            try {
              localStorage.setItem(STORAGE_KEYS.PROJECT, proj.slug);
            } catch {
              // ignore
            }
          }
          closeModal();
          toast(`Project "${name}" saved`, 'success');
          await bootstrap(state.activeProjectSlug);
          connectSse();
        } catch (err) {
          toast(`Failed to save project: ${err.message}`, 'error');
        }
        break;
      }

      case 'submit-new-item': {
        const prNumRaw = String(fd.get('pr_number') || '').trim();
        const prUrlRaw = String(fd.get('pr_url') || '').trim();
        const payload = {
          project_slug: state.activeProjectSlug,
          external_id: String(fd.get('external_id') || '').trim() || null,
          title: String(fd.get('title') || '').trim(),
          kind: String(fd.get('kind') || 'task'),
          status: String(fd.get('status') || 'ready'),
          priority: String(fd.get('priority') || 'P2'),
          description: String(fd.get('description') || '').trim(),
          author_id: state.operatorId,
          author_model: 'human',
          pr_number: prNumRaw ? Number(prNumRaw) : null,
          pr_url: prUrlRaw ? sanitizeUrl(prUrlRaw) : null,
          branch: String(fd.get('branch') || '').trim() || null,
          head_sha: String(fd.get('head_sha') || '').trim() || null,
          checks_status: null,
        };
        try {
          const created = await api.createItem(payload);
          if (created && created.id) {
            state.items = upsertByKey(state.items, created, 'id');
            renderAll();
          }
          closeModal();
          toast(`Created "${payload.title}"`, 'success');
        } catch (err) {
          toast(`Failed to create item: ${err.message}`, 'error');
        }
        break;
      }

      case 'submit-lock-form': {
        const resource = String(fd.get('resource') || '').trim();
        const ttlSecs = Number(fd.get('ttl_secs') || 900);
        const payload = {
          project_slug: state.activeProjectSlug,
          resource,
          holder_id: state.operatorId,
          reason: String(fd.get('reason') || '').trim() || null,
          ttl_secs: Number.isFinite(ttlSecs) && ttlSecs >= 30 ? ttlSecs : 900,
          force: fd.get('force') === 'on',
        };
        try {
          const lock = await api.acquireLock(payload);
          if (lock && lock.resource) {
            state.locks = [
              ...state.locks.filter((l) => !(l.project_slug === lock.project_slug && l.resource === lock.resource)),
              lock,
            ];
            renderOpsStrip();
          }
          closeModal();
          toast(`Acquired lock "${resource}"`, 'success');
        } catch (err) {
          toast(`Lock acquisition failed: ${err.message}`, 'error');
        }
        break;
      }

      case 'submit-item-review': {
        const itemId = form.getAttribute('data-item-id');
        const verdict = String(fd.get('verdict') || 'commented');
        const headSha = String(fd.get('head_sha') || '').trim();
        const summary = String(fd.get('summary') || '').trim();
        const postToGithub = fd.get('post_to_github') === 'on';
        if (!itemId || !headSha || !summary) {
          toast('Verdict, HEAD SHA, and summary are required', 'warning');
          return;
        }
        const findings = drawerReviewFindings
          .filter((f) => f.summary.trim() || f.file_line.trim())
          .map((f) => ({
            severity: f.severity || 'medium',
            file_line: f.file_line.trim() || 'general',
            summary: f.summary.trim() || 'See details',
            trace: f.trace.trim() || null,
            fix: f.fix.trim() || null,
          }));
        try {
          const res = await api.submitReview(itemId, {
            item_id: itemId,
            reviewer_id: state.operatorId,
            reviewer_model: 'human',
            head_sha: headSha,
            verdict,
            summary,
            findings,
            post_to_github: postToGithub,
          });
          const reviewObj = res?.review || res;
          if (reviewObj && reviewObj.id) {
            const list = state.reviewsByItem[itemId] || [];
            state.reviewsByItem = {
              ...state.reviewsByItem,
              [itemId]: upsertByKey(list, reviewObj, 'id'),
            };
          }
          if (res?.item && res.item.id) {
            state.items = upsertByKey(state.items, res.item, 'id');
          } else if (verdict === 'approved' || verdict === 'changes_requested') {
            const idx = state.items.findIndex((i) => i.id === itemId);
            if (idx !== -1) {
              const next = state.items.slice();
              next[idx] = { ...next[idx], status: verdict };
              state.items = next;
            }
          }
          drawerReviewFindings = [];
          form.reset();
          const shaInput = form.querySelector('#review-head-sha');
          if (shaInput) shaInput.value = headSha;
          renderDrawerDraftFindings();
          state.reviewQueueIds = null;
          renderAll({ preserveDrawerForms: true });
          toast(`Submitted ${formatVerdictLabel(verdict)} review`, 'success');
        } catch (err) {
          toast(`Review submission failed: ${err.message}`, 'error');
        }
        break;
      }

      case 'submit-item-thread-reply': {
        const itemId = form.getAttribute('data-item-id');
        const body = String(fd.get('body') || '').trim();
        if (!itemId || !body || !state.activeProjectSlug) return;
        try {
          const msg = await api.postMessage({
            project_slug: state.activeProjectSlug,
            channel: `item:${itemId}`,
            author_id: state.operatorId,
            author_display: state.operatorId,
            body,
            mentions: extractMentions(body),
            source: 'web',
          });
          if (msg && msg.seq !== undefined) {
            applyHubEvent(state, { type: 'message_posted', data: msg });
            renderSeqReadout();
            renderDrawer(true);
          }
          form.reset();
        } catch (err) {
          toast(`Failed to post comment: ${err.message}`, 'error');
        }
        break;
      }

      case 'submit-channel-message': {
        const body = String(dom.channelMessageInput?.value || '').trim();
        if (!body || !state.activeProjectSlug) return;
        const mirrorToDiscord = Boolean(dom.composerMirrorDiscord?.checked);
        try {
          const msg = await api.postMessage({
            project_slug: state.activeProjectSlug,
            channel: state.activeChannel,
            author_id: state.operatorId,
            author_display: state.operatorId,
            body,
            mentions: extractMentions(body),
            source: 'web',
            mirror_to_discord: mirrorToDiscord,
          });
          if (msg && msg.seq !== undefined) {
            applyHubEvent(state, { type: 'message_posted', data: msg });
            renderSeqReadout();
          }
          if (dom.channelMessageInput) dom.channelMessageInput.value = '';
          userScrolledFeedUp = false;
          renderChannels(true);
        } catch (err) {
          toast(`Failed to post message: ${err.message}`, 'error');
        }
        break;
      }

      case 'submit-new-thread': {
        const title = String(fd.get('title') || '').trim();
        const body = String(fd.get('body') || '').trim();
        if (!title || !body || !state.activeProjectSlug) return;
        try {
          const thread = await api.createThread({
            project_slug: state.activeProjectSlug,
            title,
            body,
            category: String(fd.get('category') || 'general'),
            author_id: state.operatorId,
            author_model: 'human',
            tags: parseCsvOrLines(String(fd.get('tags') || '')),
            pinned: fd.get('pinned') === 'on',
          });
          if (thread && thread.id) {
            state.threads = upsertByKey(state.threads, thread, 'id');
            state.selectedThreadId = thread.id;
            renderTabCounts();
            renderForumList();
            renderForumThreadDetail(false);
          }
          closeModal();
          toast('Forum thread created', 'success');
        } catch (err) {
          toast(`Failed to create thread: ${err.message}`, 'error');
        }
        break;
      }

      case 'submit-thread-reply': {
        const threadId = form.getAttribute('data-thread-id');
        const body = String(fd.get('body') || '').trim();
        if (!threadId || !body || !state.activeProjectSlug) return;
        try {
          const msg = await api.postMessage({
            project_slug: state.activeProjectSlug,
            channel: `thread:${threadId}`,
            author_id: state.operatorId,
            author_display: state.operatorId,
            body,
            mentions: extractMentions(body),
            source: 'web',
          });
          if (msg && msg.seq !== undefined) {
            applyHubEvent(state, { type: 'message_posted', data: msg });
            renderSeqReadout();
            renderForumList();
            renderForumThreadDetail(true);
          }
          form.reset();
        } catch (err) {
          toast(`Failed to post reply: ${err.message}`, 'error');
        }
        break;
      }

      default:
        break;
    }
  });

  // Live input handlers
  document.addEventListener('input', (event) => {
    const el = event.target;
    if (el.id === 'proj-name') {
      const slugInput = document.getElementById('proj-slug');
      if (slugInput && !slugInput.readOnly && !slugInput.dataset.touched) {
        slugInput.value = slugify(el.value);
      }
      return;
    }
    if (el.id === 'proj-slug') {
      el.dataset.touched = '1';
      return;
    }
    if (el.hasAttribute('data-finding-field')) {
      const idx = Number(el.getAttribute('data-index'));
      const field = el.getAttribute('data-finding-field');
      if (Number.isInteger(idx) && drawerReviewFindings[idx] && field) {
        drawerReviewFindings[idx][field] = el.value;
      }
    }
  });

  dom.projectSelect?.addEventListener('change', async () => {
    state.activeProjectSlug = dom.projectSelect.value;
    state.selectedItemId = null;
    state.drawerOpen = false;
    state.selectedThreadId = null;
    state.reviewQueueIds = null;
    try {
      localStorage.setItem(STORAGE_KEYS.PROJECT, state.activeProjectSlug);
    } catch {
      // ignore
    }
    await bootstrap(state.activeProjectSlug);
    connectSse();
  });

  dom.kanbanSearch?.addEventListener('input', () => {
    state.kanbanFilters.search = dom.kanbanSearch.value;
    renderKanban();
  });

  dom.kanbanModelFilter?.addEventListener('change', () => {
    state.kanbanFilters.modelFamily = dom.kanbanModelFilter.value;
    renderKanban();
  });

  dom.kanbanKindFilter?.addEventListener('change', () => {
    state.kanbanFilters.kind = dom.kanbanKindFilter.value;
    renderKanban();
  });

  dom.kanbanShowExtra?.addEventListener('change', () => {
    state.kanbanFilters.showExtra = dom.kanbanShowExtra.checked;
    renderKanban();
  });

  dom.reviewModelFamily?.addEventListener('change', () => {
    state.reviewFilters.reviewerFamily = dom.reviewModelFamily.value;
    refreshReviewQueue();
  });

  dom.forumSearch?.addEventListener('input', () => {
    state.forumFilters.search = dom.forumSearch.value;
    renderForumList();
  });

  dom.channelFeed?.addEventListener('scroll', () => {
    const el = dom.channelFeed;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    userScrolledFeedUp = distanceFromBottom > 48;
    if (!userScrolledFeedUp) {
      dom.jumpLatestBtn?.classList.add('hidden');
    }
  });

  // Keyboard shortcuts: Esc closes modal/drawer, Cmd/Ctrl+Enter submits composers, 1-4 switch tabs
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      if (state.activeModal) {
        closeModal();
      } else if (state.drawerOpen) {
        closeDrawer();
      }
      return;
    }

    if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
      const form = event.target?.closest?.('form[data-action]');
      if (form) {
        event.preventDefault();
        form.requestSubmit();
      }
      return;
    }

    const tag = event.target?.tagName;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || state.activeModal || state.drawerOpen) {
      return;
    }
    if (event.key === '/' && state.activeTab === 'kanban') {
      event.preventDefault();
      dom.kanbanSearch?.focus();
    } else if (event.key === '1') {
      switchTab('kanban');
    } else if (event.key === '2') {
      switchTab('reviews');
    } else if (event.key === '3') {
      switchTab('channels');
    } else if (event.key === '4') {
      switchTab('forum');
    }
  });

  window.addEventListener('beforeunload', () => {
    stopSse();
    if (tickerInterval) clearInterval(tickerInterval);
  });

  // Initial boot
  applyTheme(state.theme);
  renderAll({ preserveDrawerForms: false, preserveForumComposer: false });
  tickerInterval = setInterval(tickCountdowns, 1000);
  bootstrap(state.activeProjectSlug).then(() => {
    if (!ssePausedForAuth) connectSse();
  });

  return { state, api, connectSse, stopSse };
}

// Auto-boot only in browser contexts (keeps Node unit tests completely pure)
if (typeof window !== 'undefined' && typeof document !== 'undefined') {
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => initApp(), { once: true });
  } else {
    initApp();
  }
}
