/**
 * First-class in-app Bridge links for messages, deep links, and Apple Shortcuts.
 *
 * Supported syntaxes in Markdown, prose, and native URLs:
 * - Explicit links: `[label](bridge://item/<id>)`, `[label](bridge://thread/<id>?seq=<n>)`,
 *   `[label](bridge://pr/<num>)`, `[label](bridge://message/<seq>)`,
 *   `[label](bridge://channel/<name>?seq=<n>)`, `[label](bridge://now|chat|reviews|board|hub|flows)`,
 *   `bridge://flows/<id>`, `bridge://flows/<id>/run?project=<slug>&dryRun=0|1&autoRun=1&inputs=...`,
 *   `bridge://flows/runs/<runId>`
 * - Relative in-app paths: `[label](/item/<id>)`, `[label](/thread/<id>?seq=<n>)`,
 *   `[label](/pr/<num>)`, `[label](/message/<seq>)`, `[label](/chat/<channel>)`,
 *   `[label](/now|/chat|/reviews|/board|/hub|/flows)`, `/flows/<id>`, `/flows/<id>/run?...`
 * - Compact inline refs (plain or inside backticks): `item:<id>`, `task:<id>`,
 *   `thread:<id>`, `thread:<id>#<seq>`, `msg:<seq>`, `message:<seq>`, `#<channel-slug>`
 */

export type BridgeTab = 'now' | 'chat' | 'reviews' | 'board' | 'hub' | 'flows';

export interface BridgeFlowLinkTarget {
  kind: 'flow';
  flowId?: string;
  runId?: string;
  action?: 'open' | 'run';
  projectSlug?: string;
  dryRun?: boolean;
  autoRun?: boolean;
  inputs?: Record<string, unknown>;
  rawInputs?: string;
  source?: string;
}

export type BridgeLinkTarget =
  | { kind: 'item'; id: string }
  | { kind: 'thread'; id: string; seq?: number }
  | { kind: 'pr'; prNumber: number }
  | { kind: 'message'; seq: number }
  | { kind: 'channel'; channel: string; seq?: number }
  | { kind: 'tab'; tab: BridgeTab }
  | BridgeFlowLinkTarget;

const BRIDGE_TABS = new Set<string>(['now', 'chat', 'reviews', 'board', 'hub', 'flows']);

function safeDecodeURIComponent(raw: string): string {
  try {
    return decodeURIComponent(raw.replace(/\+/g, ' '));
  } catch {
    return raw;
  }
}

function parsePositiveInt(raw: string | null | undefined): number | undefined {
  if (!raw) return undefined;
  const trimmed = raw.trim();
  if (!/^\d{1,9}$/.test(trimmed)) return undefined;
  const n = Number(trimmed);
  return Number.isSafeInteger(n) && n > 0 ? n : undefined;
}

function parseBoolParam(raw: string | undefined): boolean | undefined {
  if (!raw) return undefined;
  const norm = raw.trim().toLowerCase();
  if (norm === '1' || norm === 'true' || norm === 'yes' || norm === 'on') return true;
  if (norm === '0' || norm === 'false' || norm === 'no' || norm === 'off') return false;
  return undefined;
}

function parseQueryParams(query?: string): Record<string, string> {
  const out: Record<string, string> = {};
  if (!query) return out;
  for (const part of query.split('&')) {
    if (!part) continue;
    const eqIdx = part.indexOf('=');
    const rawKey = eqIdx >= 0 ? part.slice(0, eqIdx) : part;
    const rawVal = eqIdx >= 0 ? part.slice(eqIdx + 1) : '';
    const key = safeDecodeURIComponent(rawKey).trim().toLowerCase();
    if (!key) continue;
    out[key] = safeDecodeURIComponent(rawVal);
  }
  return out;
}

function parseSeqFromQueryAndHash(query?: string, hash?: string): number | undefined {
  if (query) {
    for (const part of query.split('&')) {
      const [k, v] = part.split('=');
      if (k && k.toLowerCase() === 'seq') {
        const parsed = parsePositiveInt(v);
        if (parsed !== undefined) return parsed;
      }
    }
  }
  if (hash) {
    const clean = hash.replace(/^#/, '').replace(/^seq=/i, '').replace(/^msg-/i, '');
    return parsePositiveInt(clean);
  }
  return undefined;
}

function sanitizeEntityId(raw: string | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{3,63}$/.test(trimmed)) return null;
  return trimmed;
}

function sanitizeFlowId(raw: string | undefined): string | null {
  if (!raw) return null;
  const trimmed = safeDecodeURIComponent(raw).trim();
  if (!trimmed || trimmed.includes('..')) return null;
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(trimmed)) return null;
  return trimmed;
}

function sanitizeProjectSlug(raw: string | undefined): string | null {
  if (!raw) return null;
  const trimmed = safeDecodeURIComponent(raw).trim();
  if (!trimmed || trimmed.includes('..')) return null;
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/.test(trimmed)) return null;
  return trimmed;
}

function sanitizeSource(raw: string | undefined): string | undefined {
  if (!raw) return undefined;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 48) return undefined;
  return /^[a-zA-Z0-9._-]+$/.test(trimmed) ? trimmed : undefined;
}

/**
 * Parses `inputs` (JSON object or plain text) and/or `note` deep-link parameters into a
 * `Record<string, unknown>` suitable for `flowsApi.runFlow(..., { inputs })`.
 */
export function parseFlowDeepLinkInputs(
  rawInputs?: string | null,
  note?: string | null,
): Record<string, unknown> | undefined {
  const result: Record<string, unknown> = {};
  const trimmedInputs = typeof rawInputs === 'string' ? rawInputs.trim() : '';
  const trimmedNote = typeof note === 'string' ? note.trim() : '';

  if (trimmedInputs) {
    let parsedObj: Record<string, unknown> | null = null;
    if (trimmedInputs.startsWith('{') && trimmedInputs.endsWith('}')) {
      try {
        const parsed: unknown = JSON.parse(trimmedInputs);
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
          parsedObj = parsed as Record<string, unknown>;
        }
      } catch {
        parsedObj = null;
      }
    }
    if (parsedObj) {
      Object.assign(result, parsedObj);
    } else {
      result.note = trimmedInputs;
      result.prompt = trimmedInputs;
    }
  }

  if (trimmedNote) {
    if (result.note === undefined) result.note = trimmedNote;
    if (result.prompt === undefined) result.prompt = trimmedNote;
  }

  return Object.keys(result).length > 0 ? result : undefined;
}

/**
 * Valid Bridge channel slug for `#channel` auto-linking.
 * Excludes CSS hex colors (`#fff`, `#aabbcc`, `#deadbeef`) by requiring at least one
 * non-hex letter (`g-z`) or separator (`-`/`_`).
 */
export function isChannelSlug(raw: string): boolean {
  const s = raw.trim().toLowerCase();
  if (!/^[a-z][a-z0-9_-]{1,31}$/.test(s)) return false;
  return /[g-z_-]/.test(s);
}

/**
 * Parses a `bridge://...` URL or relative `/item/...`, `/thread/...`, `/chat/...`, `/flows/...`
 * path into a structured in-app `BridgeLinkTarget`.
 */
export function parseBridgeUrl(raw: string): BridgeLinkTarget | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  let rest: string;
  if (/^bridge:\/\//i.test(trimmed)) {
    rest = trimmed.slice('bridge://'.length);
  } else if (trimmed.startsWith('/') && !trimmed.startsWith('//') && !trimmed.startsWith('/api/')) {
    rest = trimmed.slice(1);
  } else {
    return null;
  }

  // Split path, query, and hash without requiring WHATWG URL parser for custom schemes
  let hashPart: string | undefined;
  const hashIdx = rest.indexOf('#');
  if (hashIdx >= 0) {
    hashPart = rest.slice(hashIdx + 1);
    rest = rest.slice(0, hashIdx);
  }

  let queryPart: string | undefined;
  const queryIdx = rest.indexOf('?');
  if (queryIdx >= 0) {
    queryPart = rest.slice(queryIdx + 1);
    rest = rest.slice(0, queryIdx);
  }

  let segments = rest
    .split('/')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  if (segments.length === 0) return null;

  // Support Expo Router tab-group paths like `/(tabs)/flows?...`
  if (segments[0] === '(tabs)' && segments.length > 1) {
    segments = segments.slice(1);
  }

  const head = segments[0]!.toLowerCase();
  const second = segments[1];
  const third = segments[2];
  const seq = parseSeqFromQueryAndHash(queryPart, hashPart);

  if (head === 'item' || head === 'task' || head === 'items' || head === 'tasks') {
    const id = sanitizeEntityId(second);
    return id ? { kind: 'item', id } : null;
  }

  if (head === 'thread' || head === 'threads') {
    const id = sanitizeEntityId(second);
    return id ? { kind: 'thread', id, ...(seq !== undefined ? { seq } : {}) } : null;
  }

  if (head === 'pr' || head === 'prs' || head === 'pull') {
    const prNumber = parsePositiveInt(second);
    return prNumber !== undefined ? { kind: 'pr', prNumber } : null;
  }

  if (head === 'message' || head === 'msg' || head === 'messages') {
    const msgSeq = parsePositiveInt(second) ?? seq;
    return msgSeq !== undefined ? { kind: 'message', seq: msgSeq } : null;
  }

  if (head === 'channel' || head === 'channels' || (head === 'chat' && second)) {
    const chan = second?.replace(/^#/, '').trim().toLowerCase();
    if (chan && /^[a-z0-9][a-z0-9_-]{0,47}$/.test(chan)) {
      return { kind: 'channel', channel: chan, ...(seq !== undefined ? { seq } : {}) };
    }
    return null;
  }

  if (head === 'flows' || head === 'flow') {
    if (segments.length > 3) return null;

    const params = parseQueryParams(queryPart);
    const projectSlug =
      sanitizeProjectSlug(params.project ?? params.projectslug ?? params.project_slug) ?? undefined;
    const dryRun = parseBoolParam(params.dryrun ?? params.dry_run);
    const autoRunParam = parseBoolParam(params.autorun ?? params.auto_run);
    const rawInputs = params.inputs?.trim() || undefined;
    const rawNote = params.note?.trim() || undefined;
    const inputs = parseFlowDeepLinkInputs(rawInputs, rawNote);
    const source = sanitizeSource(params.source);

    if (segments.length === 1) {
      const flowId = sanitizeFlowId(params.flowid ?? params.flow_id) ?? undefined;
      const runId = sanitizeFlowId(params.runid ?? params.run_id) ?? undefined;
      const hasFlowParams =
        flowId !== undefined ||
        runId !== undefined ||
        projectSlug !== undefined ||
        dryRun !== undefined ||
        autoRunParam !== undefined ||
        inputs !== undefined ||
        source !== undefined;

      if (!hasFlowParams) {
        return { kind: 'tab', tab: 'flows' };
      }

      const action: 'open' | 'run' | undefined = flowId
        ? autoRunParam
          ? 'run'
          : 'open'
        : undefined;

      return {
        kind: 'flow',
        ...(flowId ? { flowId } : {}),
        ...(runId ? { runId } : {}),
        ...(action ? { action } : {}),
        ...(projectSlug ? { projectSlug } : {}),
        ...(dryRun !== undefined ? { dryRun } : {}),
        ...(autoRunParam !== undefined ? { autoRun: autoRunParam } : {}),
        ...(inputs ? { inputs } : {}),
        ...(rawInputs ? { rawInputs } : rawNote ? { rawInputs: rawNote } : {}),
        ...(source ? { source } : {}),
      };
    }

    if (segments.length === 2) {
      if (second?.toLowerCase() === 'runs' || second?.toLowerCase() === 'run') {
        return null;
      }
      const flowId = sanitizeFlowId(second);
      if (!flowId) return null;
      const action: 'open' | 'run' = autoRunParam ? 'run' : 'open';
      return {
        kind: 'flow',
        flowId,
        action,
        ...(projectSlug ? { projectSlug } : {}),
        ...(dryRun !== undefined ? { dryRun } : {}),
        ...(autoRunParam !== undefined ? { autoRun: autoRunParam } : {}),
        ...(inputs ? { inputs } : {}),
        ...(rawInputs ? { rawInputs } : rawNote ? { rawInputs: rawNote } : {}),
        ...(source ? { source } : {}),
      };
    }

    // segments.length === 3
    if (second?.toLowerCase() === 'runs' || second?.toLowerCase() === 'run') {
      const runId = sanitizeFlowId(third);
      if (!runId) return null;
      return {
        kind: 'flow',
        runId,
        ...(projectSlug ? { projectSlug } : {}),
        ...(source ? { source } : {}),
      };
    }

    if (third?.toLowerCase() !== 'run') {
      return null;
    }

    const flowId = sanitizeFlowId(second);
    if (!flowId) return null;
    const autoRun = autoRunParam !== undefined ? autoRunParam : true;

    return {
      kind: 'flow',
      flowId,
      action: 'run',
      autoRun,
      ...(projectSlug ? { projectSlug } : {}),
      ...(dryRun !== undefined ? { dryRun } : {}),
      ...(inputs ? { inputs } : {}),
      ...(rawInputs ? { rawInputs } : rawNote ? { rawInputs: rawNote } : {}),
      ...(source ? { source } : {}),
    };
  }

  if (BRIDGE_TABS.has(head) && segments.length === 1) {
    if (head === 'chat' && queryPart) {
      for (const part of queryPart.split('&')) {
        const [k, v] = part.split('=');
        if (k && k.toLowerCase() === 'channel' && v) {
          const chan = safeDecodeURIComponent(v).replace(/^#/, '').trim().toLowerCase();
          if (/^[a-z0-9][a-z0-9_-]{0,47}$/.test(chan)) {
            return { kind: 'channel', channel: chan, ...(seq !== undefined ? { seq } : {}) };
          }
        }
      }
    }
    return { kind: 'tab', tab: head as BridgeTab };
  }

  return null;
}

/**
 * Formats a parsed `BridgeFlowLinkTarget` into a typed Expo Router href targeting `/(tabs)/flows`.
 */
export function buildFlowsTabHref(target: BridgeFlowLinkTarget): string {
  const entries: [string, string][] = [];
  if (target.flowId) entries.push(['flowId', target.flowId]);
  if (target.runId) entries.push(['runId', target.runId]);
  if (target.projectSlug) entries.push(['project', target.projectSlug]);
  if (target.autoRun !== undefined) {
    entries.push(['autoRun', target.autoRun ? '1' : '0']);
  } else if (target.action === 'run') {
    entries.push(['autoRun', '1']);
  }
  if (target.dryRun !== undefined) {
    entries.push(['dryRun', target.dryRun ? '1' : '0']);
  }
  if (target.rawInputs) {
    entries.push(['inputs', target.rawInputs]);
  } else if (target.inputs && Object.keys(target.inputs).length > 0) {
    entries.push(['inputs', JSON.stringify(target.inputs)]);
  }
  if (target.source) entries.push(['source', target.source]);

  if (entries.length === 0) return '/(tabs)/flows';
  const qs = entries
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`)
    .join('&');
  return `/(tabs)/flows?${qs}`;
}

/**
 * Resolves a `bridge://flows...` / `/flows...` URL or parsed `BridgeLinkTarget` directly into
 * an Expo Router href (`/(tabs)/flows` or `/(tabs)/flows?...`), returning `null` for non-flow links.
 */
export function resolveBridgeFlowHref(urlOrTarget: string | BridgeLinkTarget): string | null {
  const target = typeof urlOrTarget === 'string' ? parseBridgeUrl(urlOrTarget) : urlOrTarget;
  if (!target) return null;
  if (target.kind === 'tab' && target.tab === 'flows') {
    return '/(tabs)/flows';
  }
  if (target.kind === 'flow') {
    return buildFlowsTabHref(target);
  }
  return null;
}

/**
 * Parses compact inline tokens like `item:96e7658e`, `thread:1448cc98#457`,
 * `msg:457`, or `#reviews`.
 */
export function parseBridgeRefToken(raw: string): BridgeLinkTarget | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  const itemMatch = /^(?:item|task):([a-zA-Z0-9][a-zA-Z0-9_-]{5,63})$/i.exec(trimmed);
  if (itemMatch) {
    return { kind: 'item', id: itemMatch[1]! };
  }

  const threadMatch = /^thread:([a-zA-Z0-9][a-zA-Z0-9_-]{5,63})(?:(?:#|\?seq=)(\d{1,9}))?$/i.exec(
    trimmed,
  );
  if (threadMatch) {
    const seq = parsePositiveInt(threadMatch[2]);
    return { kind: 'thread', id: threadMatch[1]!, ...(seq !== undefined ? { seq } : {}) };
  }

  const msgMatch = /^(?:msg|message):(\d{1,9})$/i.exec(trimmed);
  if (msgMatch) {
    const seq = parsePositiveInt(msgMatch[1]);
    return seq !== undefined ? { kind: 'message', seq } : null;
  }

  if (trimmed.startsWith('#') && !trimmed.includes(' ')) {
    const slug = trimmed.slice(1);
    if (isChannelSlug(slug)) {
      return { kind: 'channel', channel: slug.toLowerCase() };
    }
  }

  return null;
}

/**
 * Builds a copy-ready Markdown deep link pointing to a specific Bridge message.
 */
export function formatMessageDeepLink(msg: { seq: number; channel: string }): string {
  const ch = msg.channel.trim();
  if (ch.startsWith('thread:')) {
    const tid = ch.slice('thread:'.length);
    return `[#${msg.seq}](bridge://thread/${tid}?seq=${msg.seq})`;
  }
  if (ch.startsWith('item:')) {
    const iid = ch.slice('item:'.length);
    return `[#${msg.seq}](bridge://item/${iid})`;
  }
  const cleanCh = ch.replace(/^#/, '');
  return `[#${msg.seq} in #${cleanCh}](bridge://channel/${cleanCh}?seq=${msg.seq})`;
}

/**
 * Builds a copy-ready Markdown deep link pointing to a Bridge work item / PR.
 */
export function formatItemDeepLink(item: {
  id: string;
  title?: string;
  pr_number?: number | null;
}): string {
  const shortId = item.id.slice(0, 8);
  const cleanTitle = (item.title ?? '').replace(/[\[\]]/g, '').trim();
  const label = item.pr_number
    ? `PR #${item.pr_number}${cleanTitle ? ` — ${cleanTitle}` : ''}`
    : cleanTitle
      ? `${cleanTitle} (${shortId})`
      : `item:${shortId}`;
  return `[${label}](bridge://item/${item.id})`;
}

/**
 * Builds a copy-ready Markdown deep link pointing to a Bridge forum thread.
 */
export function formatThreadDeepLink(thread: { id: string; title?: string }): string {
  const shortId = thread.id.slice(0, 8);
  const cleanTitle = (thread.title ?? '').replace(/[\[\]]/g, '').trim();
  const label = cleanTitle ? cleanTitle : `thread:${shortId}`;
  return `[${label}](bridge://thread/${thread.id})`;
}

/**
 * Builds a copy-ready Markdown deep link pointing to a Bridge Flow (open or one-tap run).
 */
export function formatFlowDeepLink(flow: {
  id: string;
  name?: string;
  projectSlug?: string;
  run?: boolean;
  dryRun?: boolean;
}): string {
  const cleanName = (flow.name ?? '').replace(/[\[\]]/g, '').trim();
  const label = cleanName || flow.id;
  const encodedId = encodeURIComponent(flow.id.trim());
  const params: [string, string][] = [];
  if (flow.projectSlug?.trim()) params.push(['project', flow.projectSlug.trim()]);
  if (flow.run) {
    params.push(['autoRun', '1']);
    params.push(['dryRun', flow.dryRun ? '1' : '0']);
  }
  const qs =
    params.length > 0
      ? `?${params.map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`).join('&')}`
      : '';
  const path = flow.run ? `bridge://flows/${encodedId}/run${qs}` : `bridge://flows/${encodedId}${qs}`;
  return `[${label}](${path})`;
}
