import type { ApprovalRequest, Message } from '@/types/bridge';

export type InlineApprovalMode = 'card' | 'audit_chip';

export interface ParsedApprovalMessage {
  kind: 'request' | 'audit';
  approvalId: string;
  isDecision: boolean;
}

export type ResolvedInlineApproval =
  | { mode: 'card'; approval: ApprovalRequest }
  | { mode: 'audit_chip'; approval: ApprovalRequest }
  | { mode: 'missing'; approvalId: string };

export interface ChannelApprovalIndex {
  bySeq: Map<number, ApprovalRequest>;
  byId: Map<string, ApprovalRequest>;
}

const REQUEST_HEADER_RE = /^\[(Approval Requested|Decision Needed)\]/i;
const AUDIT_HEADER_RE =
  /^(?:@[A-Za-z0-9._-]+\s+)?\[(Decision Made|Approval Decided|Approval Cancelled|Decision Cancelled)\]/i;
const EXPLICIT_ID_RE = /(?:Approval|Decision)\s+ID:\s*(apr-[0-9a-f-]{8,64})/i;
const FALLBACK_ID_RE = /\b(apr-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}|apr-[0-9a-f]{8,36})\b/i;

/**
 * Inspects a chat/thread message body to determine whether it is a hub-generated
 * approval/decision request message or decision audit message, extracting its `apr-...` ID.
 */
export function parseApprovalMessage(body: string): ParsedApprovalMessage | null {
  const trimmed = body.trimStart();
  const reqMatch = REQUEST_HEADER_RE.exec(trimmed);
  if (reqMatch) {
    const idMatch = EXPLICIT_ID_RE.exec(trimmed) ?? FALLBACK_ID_RE.exec(trimmed);
    if (!idMatch) return null;
    return {
      kind: 'request',
      approvalId: idMatch[1].toLowerCase(),
      isDecision: reqMatch[1].toLowerCase() === 'decision needed',
    };
  }

  const auditMatch = AUDIT_HEADER_RE.exec(trimmed);
  if (auditMatch) {
    const idMatch = EXPLICIT_ID_RE.exec(trimmed) ?? FALLBACK_ID_RE.exec(trimmed);
    if (!idMatch) return null;
    const tag = auditMatch[1].toLowerCase();
    return {
      kind: 'audit',
      approvalId: idMatch[1].toLowerCase(),
      isDecision: tag.startsWith('decision'),
    };
  }

  return null;
}

/**
 * Builds fast lookup maps for inline approval/decision resolution in a channel, forum thread,
 * or item thread.
 */
export function buildChannelApprovalIndex(
  approvals: ApprovalRequest[],
  channel: string,
  projectSlug?: string | null,
): ChannelApprovalIndex {
  const bySeq = new Map<number, ApprovalRequest>();
  const byId = new Map<string, ApprovalRequest>();
  for (const apr of approvals) {
    byId.set(apr.id.toLowerCase(), apr);
    if (
      apr.message_seq != null &&
      apr.channel === channel &&
      (!projectSlug || apr.project_slug === projectSlug)
    ) {
      bySeq.set(apr.message_seq, apr);
    }
  }
  return { bySeq, byId };
}

/**
 * Resolves whether `message` should render an inline `<ApprovalCard compact />`, a compact
 * resolved audit chip, or keep normal `<RichText>` (graceful fallback when absent).
 */
export function resolveInlineApproval(
  message: Message,
  index: ChannelApprovalIndex,
): ResolvedInlineApproval | null {
  const bySeqHit = index.bySeq.get(message.seq);
  if (bySeqHit) {
    return { mode: 'card', approval: bySeqHit };
  }

  const parsed = parseApprovalMessage(message.body);
  if (!parsed) return null;

  const byIdHit = index.byId.get(parsed.approvalId);
  if (byIdHit) {
    if (parsed.kind === 'request') {
      // Scope body-ID card fallback strictly to the card's own project, channel, and original
      // message/requester so quoting an `apr-…` ID in another thread cannot surface a live card
      // or hide the poster's text.
      const sameProject = byIdHit.project_slug === message.project_slug;
      const sameChannel = byIdHit.channel === message.channel;
      const matchesSeq = byIdHit.message_seq == null || byIdHit.message_seq === message.seq;
      const trustedAuthor =
        message.source === 'system' ||
        message.author_id.toLowerCase() === byIdHit.requester_id.toLowerCase();
      if (!sameProject || !sameChannel || !matchesSeq || !trustedAuthor) {
        return null;
      }
      return { mode: 'card', approval: byIdHit };
    }

    if (byIdHit.project_slug !== message.project_slug) {
      return null;
    }
    return { mode: 'audit_chip', approval: byIdHit };
  }

  return { mode: 'missing', approvalId: parsed.approvalId };
}

/**
 * Collects distinct `apr-...` IDs referenced by `messages` that are not yet hydrated in `index`.
 */
export function collectMissingApprovalIds(
  messages: Message[],
  index: ChannelApprovalIndex,
  maxIds = 12,
): string[] {
  const missing: string[] = [];
  const seen = new Set<string>();
  for (const msg of messages) {
    const resolved = resolveInlineApproval(msg, index);
    if (resolved?.mode === 'missing' && !seen.has(resolved.approvalId)) {
      seen.add(resolved.approvalId);
      missing.push(resolved.approvalId);
      if (missing.length >= maxIds) break;
    }
  }
  return missing;
}
