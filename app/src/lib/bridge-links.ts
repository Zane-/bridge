/**
 * First-class in-app Bridge links for messages.
 *
 * Supported syntaxes in Markdown and prose:
 * - Explicit links: `[label](bridge://item/<id>)`, `[label](bridge://thread/<id>?seq=<n>)`,
 *   `[label](bridge://pr/<num>)`, `[label](bridge://message/<seq>)`,
 *   `[label](bridge://channel/<name>?seq=<n>)`, `[label](bridge://now|chat|reviews|board|hub)`
 * - Relative in-app paths: `[label](/item/<id>)`, `[label](/thread/<id>?seq=<n>)`,
 *   `[label](/pr/<num>)`, `[label](/message/<seq>)`, `[label](/chat/<channel>)`,
 *   `[label](/now|/chat|/reviews|/board|/hub)`
 * - Compact inline refs (plain or inside backticks): `item:<id>`, `task:<id>`,
 *   `thread:<id>`, `thread:<id>#<seq>`, `msg:<seq>`, `message:<seq>`, `#<channel-slug>`
 */

export type BridgeTab = 'now' | 'chat' | 'reviews' | 'board' | 'hub';

export type BridgeLinkTarget =
  | { kind: 'item'; id: string }
  | { kind: 'thread'; id: string; seq?: number }
  | { kind: 'pr'; prNumber: number }
  | { kind: 'message'; seq: number }
  | { kind: 'channel'; channel: string; seq?: number }
  | { kind: 'tab'; tab: BridgeTab };

const BRIDGE_TABS = new Set<string>(['now', 'chat', 'reviews', 'board', 'hub']);

function parsePositiveInt(raw: string | null | undefined): number | undefined {
  if (!raw) return undefined;
  const trimmed = raw.trim();
  if (!/^\d{1,9}$/.test(trimmed)) return undefined;
  const n = Number(trimmed);
  return Number.isSafeInteger(n) && n > 0 ? n : undefined;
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
 * Parses a `bridge://...` URL or relative `/item/...`, `/thread/...`, `/chat/...` path
 * into a structured in-app `BridgeLinkTarget`.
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

  const segments = rest
    .split('/')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  if (segments.length === 0) return null;

  const head = segments[0]!.toLowerCase();
  const second = segments[1];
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

  if (BRIDGE_TABS.has(head) && segments.length === 1) {
    if (head === 'chat' && queryPart) {
      for (const part of queryPart.split('&')) {
        const [k, v] = part.split('=');
        if (k && k.toLowerCase() === 'channel' && v) {
          const chan = decodeURIComponent(v).replace(/^#/, '').trim().toLowerCase();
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
