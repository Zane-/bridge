import type {
  FlowFixProposal,
  FlowFixProposalStatus,
  FlowPatchOp,
  FlowRunDetail,
  FlowRunState,
} from '../types/flows';

export interface EmbeddedFlowProposalRef {
  id: string;
  flow_id?: string;
  flow_name?: string | null;
  run_id?: string;
  project_slug?: string;
  thread_id?: string | null;
  failed_step_id?: string | null;
  title?: string;
  diagnosis?: string;
  ops?: FlowPatchOp[];
  ops_count?: number;
  status?: FlowFixProposalStatus;
  dry_run_id?: string | null;
  dry_run_summary?: string | null;
  applied_run_id?: string | null;
  created_by?: string | null;
  created_at?: string;
  updated_at?: string;
}

export interface ParsedFlowProposalBody {
  cleanedBody: string;
  proposals: EmbeddedFlowProposalRef[];
}

export type ProposalPatchDiffKind = 'add' | 'update' | 'move' | 'remove' | 'meta';

export interface ProposalPatchOpSummary {
  index: number;
  kind: ProposalPatchDiffKind;
  symbol: '+' | '~' | '⇅' | '-' | '✦';
  label: string;
  detail?: string;
  stepId?: string;
}

export interface ProposalStatusMeta {
  status: FlowFixProposalStatus;
  label: string;
  tone: 'accent' | 'success' | 'danger' | 'muted' | 'warning' | 'neutral';
  icon: 'sparkles' | 'check-circle' | 'x-circle' | 'check' | 'close';
}

export interface ProposalRunVerdictSummary {
  tone: 'success' | 'danger' | 'warning' | 'neutral';
  headline: string;
  metaLine: string | null;
  summaryText: string | null;
  errorMessage: string | null;
}

const MARKER_QUICK_HINT = 'bridge-flow-';
const HTML_COMMENT_MARKER_RE =
  /<!--\s*bridge-flow(?:-fix)?-proposal\s*:\s*([\s\S]*?)\s*-->/gi;
const FENCE_OPEN_RE = /^[ \t]{0,3}(`{3,}|~{3,})[ \t]*([^\r\n]*)$/;

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

function readOptionalString(rec: Record<string, unknown>, ...keys: string[]): string | undefined {
  for (const key of keys) {
    const val = rec[key];
    if (typeof val === 'string' && val.trim().length > 0) {
      return val.trim();
    }
  }
  return undefined;
}

function readNullableString(rec: Record<string, unknown>, ...keys: string[]): string | null | undefined {
  for (const key of keys) {
    if (!(key in rec)) continue;
    const val = rec[key];
    if (val === null) return null;
    if (typeof val === 'string') {
      const trimmed = val.trim();
      return trimmed.length > 0 ? trimmed : null;
    }
  }
  return undefined;
}

/**
 * Normalizes backend/marker status strings (snake_case or PascalCase) into a canonical
 * `FlowFixProposalStatus`.
 */
export function normalizeProposalStatus(raw: unknown): FlowFixProposalStatus {
  if (typeof raw !== 'string') return 'proposed';
  const normalized = raw
    .trim()
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/[\s-]+/g, '_')
    .toLowerCase();
  switch (normalized) {
    case 'proposed':
      return 'proposed';
    case 'dry_run_passed':
    case 'dryrun_passed':
      return 'dry_run_passed';
    case 'dry_run_failed':
    case 'dryrun_failed':
      return 'dry_run_failed';
    case 'applied':
      return 'applied';
    case 'dismissed':
      return 'dismissed';
    default:
      return 'proposed';
  }
}

export function getProposalStatusMeta(status: FlowFixProposalStatus | string | undefined): ProposalStatusMeta {
  const canonical = normalizeProposalStatus(status);
  switch (canonical) {
    case 'dry_run_passed':
      return {
        status: 'dry_run_passed',
        label: 'Dry-Run Passed',
        tone: 'success',
        icon: 'check-circle',
      };
    case 'dry_run_failed':
      return {
        status: 'dry_run_failed',
        label: 'Dry-Run Failed',
        tone: 'danger',
        icon: 'x-circle',
      };
    case 'applied':
      return {
        status: 'applied',
        label: 'Applied',
        tone: 'success',
        icon: 'check',
      };
    case 'dismissed':
      return {
        status: 'dismissed',
        label: 'Dismissed',
        tone: 'muted',
        icon: 'close',
      };
    case 'proposed':
    default:
      return {
        status: 'proposed',
        label: 'Proposed',
        tone: 'accent',
        icon: 'sparkles',
      };
  }
}

/**
 * O(n) substring pre-check so normal chat/thread messages skip all parsing work.
 */
export function hasFlowFixProposalMarker(body: string): boolean {
  return typeof body === 'string' && body.includes(MARKER_QUICK_HINT);
}

function parseProposalPayload(rawJson: string): EmbeddedFlowProposalRef | null {
  const trimmed = rawJson.trim();
  if (!trimmed.startsWith('{') || !trimmed.endsWith('}')) return null;

  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return null;
  }

  if (!isRecord(parsed)) return null;
  const rec = isRecord(parsed.proposal) ? parsed.proposal : parsed;
  const id = readOptionalString(rec, 'id', 'proposal_id');
  if (!id) return null;

  const ops = Array.isArray(rec.ops)
    ? (rec.ops.filter((item) => isRecord(item) && typeof item.op === 'string') as FlowPatchOp[])
    : undefined;
  const opsCount =
    typeof rec.ops_count === 'number' && Number.isFinite(rec.ops_count) && rec.ops_count >= 0
      ? Math.floor(rec.ops_count)
      : typeof rec.op_count === 'number' && Number.isFinite(rec.op_count) && rec.op_count >= 0
        ? Math.floor(rec.op_count)
        : ops?.length;

  const ref: EmbeddedFlowProposalRef = {
    id,
  };

  const flowId = readOptionalString(rec, 'flow_id');
  if (flowId) ref.flow_id = flowId;

  const flowName = readNullableString(rec, 'flow_name', 'flow_title');
  if (flowName !== undefined) ref.flow_name = flowName;

  const runId = readOptionalString(rec, 'run_id');
  if (runId) ref.run_id = runId;

  const projectSlug = readOptionalString(rec, 'project_slug');
  if (projectSlug) ref.project_slug = projectSlug;

  const threadId = readNullableString(rec, 'thread_id');
  if (threadId !== undefined) ref.thread_id = threadId;

  const failedStepId = readNullableString(rec, 'failed_step_id', 'step_id');
  if (failedStepId !== undefined) ref.failed_step_id = failedStepId;

  const title = readOptionalString(rec, 'title');
  if (title) ref.title = title;

  const diagnosis = readOptionalString(rec, 'diagnosis', 'summary');
  if (diagnosis) ref.diagnosis = diagnosis;

  if (ops !== undefined) ref.ops = ops;
  if (opsCount !== undefined) ref.ops_count = opsCount;

  if (typeof rec.status === 'string' && rec.status.trim()) {
    ref.status = normalizeProposalStatus(rec.status);
  }

  const dryRunId = readNullableString(rec, 'dry_run_id');
  if (dryRunId !== undefined) ref.dry_run_id = dryRunId;

  const dryRunSummary = readNullableString(rec, 'dry_run_summary');
  if (dryRunSummary !== undefined) ref.dry_run_summary = dryRunSummary;

  const appliedRunId = readNullableString(rec, 'applied_run_id');
  if (appliedRunId !== undefined) ref.applied_run_id = appliedRunId;

  const createdBy = readNullableString(rec, 'created_by');
  if (createdBy !== undefined) ref.created_by = createdBy;

  const createdAt = readOptionalString(rec, 'created_at');
  if (createdAt) ref.created_at = createdAt;

  const updatedAt = readOptionalString(rec, 'updated_at');
  if (updatedAt) ref.updated_at = updatedAt;

  return ref;
}

function mergeProposalRefs(
  existing: EmbeddedFlowProposalRef,
  incoming: EmbeddedFlowProposalRef,
): EmbeddedFlowProposalRef {
  return {
    ...existing,
    ...incoming,
    id: existing.id,
    flow_id: incoming.flow_id || existing.flow_id,
    flow_name: incoming.flow_name ?? existing.flow_name,
    run_id: incoming.run_id || existing.run_id,
    project_slug: incoming.project_slug || existing.project_slug,
    thread_id: incoming.thread_id ?? existing.thread_id,
    failed_step_id: incoming.failed_step_id ?? existing.failed_step_id,
    title: incoming.title || existing.title,
    diagnosis: incoming.diagnosis || existing.diagnosis,
    ops: incoming.ops && incoming.ops.length > 0 ? incoming.ops : existing.ops,
    ops_count: incoming.ops_count ?? existing.ops_count,
    status: incoming.status ?? existing.status,
    dry_run_id: incoming.dry_run_id ?? existing.dry_run_id,
    dry_run_summary: incoming.dry_run_summary ?? existing.dry_run_summary,
    applied_run_id: incoming.applied_run_id ?? existing.applied_run_id,
  };
}

function isProposalFenceInfo(info: string): boolean {
  const token = info.trim().split(/\s+/)[0]?.toLowerCase() ?? '';
  return token === 'bridge-flow-proposal' || token === 'bridge-flow-fix-proposal';
}

function isClosingFence(line: string, fenceChar: string, fenceLen: number): boolean {
  const match = /^[ \t]{0,3}(`{3,}|~{3,})[ \t]*$/.exec(line);
  if (!match) return false;
  const seq = match[1];
  return seq[0] === fenceChar && seq.length >= fenceLen;
}

function extractCommentMarkersFromProse(
  prose: string,
  addProposal: (ref: EmbeddedFlowProposalRef) => void,
): { text: string; stripped: boolean } {
  if (!prose.includes('<!--') || !prose.includes(MARKER_QUICK_HINT)) {
    return { text: prose, stripped: false };
  }

  let stripped = false;
  const replaced = prose.replace(HTML_COMMENT_MARKER_RE, (fullMatch, capturedJson: string) => {
    const parsed = parseProposalPayload(capturedJson);
    if (!parsed) {
      return fullMatch;
    }
    stripped = true;
    addProposal(parsed);
    return '';
  });

  return { text: replaced, stripped };
}

/**
 * Extracts embedded `<!-- bridge-flow-proposal:{...} -->` comments and
 * ```` ```bridge-flow-proposal ... ``` ```` fenced blocks from a Bridge message body.
 *
 * - Normal messages with no valid proposals are returned untouched (`cleanedBody === body`).
 * - Malformed JSON blocks or markers inside regular code fences are preserved verbatim.
 * - Valid proposal blocks are deduplicated by `id` and stripped cleanly from `cleanedBody`.
 */
export function parseFlowFixProposals(body: string): ParsedFlowProposalBody {
  if (!body || !hasFlowFixProposalMarker(body)) {
    return { cleanedBody: body ?? '', proposals: [] };
  }

  const proposalsById = new Map<string, EmbeddedFlowProposalRef>();
  const addProposal = (ref: EmbeddedFlowProposalRef) => {
    const existing = proposalsById.get(ref.id);
    if (existing) {
      proposalsById.set(ref.id, mergeProposalRefs(existing, ref));
    } else {
      proposalsById.set(ref.id, ref);
    }
  };

  // Split into lines preserving original line endings so non-proposal blocks remain exact.
  const lineTokens = body.match(/[^\n]*\n|[^\n]+/g) ?? [];
  const outSegments: string[] = [];
  let proseBuffer = '';
  let strippedAny = false;

  const flushProse = () => {
    if (!proseBuffer) return;
    const { text, stripped } = extractCommentMarkersFromProse(proseBuffer, addProposal);
    if (stripped) strippedAny = true;
    outSegments.push(text);
    proseBuffer = '';
  };

  let idx = 0;
  while (idx < lineTokens.length) {
    const rawLine = lineTokens[idx];
    const lineNoNl = rawLine.replace(/\r?\n$/, '');
    const openMatch = FENCE_OPEN_RE.exec(lineNoNl);

    if (!openMatch) {
      proseBuffer += rawLine;
      idx += 1;
      continue;
    }

    const fenceSeq = openMatch[1];
    const fenceChar = fenceSeq[0];
    const fenceLen = fenceSeq.length;
    const info = openMatch[2] ?? '';

    // Find matching closing fence (or EOF)
    let closeIdx = idx + 1;
    let foundClose = false;
    while (closeIdx < lineTokens.length) {
      const candidateNoNl = lineTokens[closeIdx].replace(/\r?\n$/, '');
      if (isClosingFence(candidateNoNl, fenceChar, fenceLen)) {
        foundClose = true;
        break;
      }
      closeIdx += 1;
    }

    const endExclusive = foundClose ? closeIdx + 1 : lineTokens.length;

    if (isProposalFenceInfo(info) && foundClose) {
      const innerPayload = lineTokens.slice(idx + 1, closeIdx).join('');
      const parsed = parseProposalPayload(innerPayload);
      if (parsed) {
        flushProse();
        addProposal(parsed);
        strippedAny = true;
        idx = endExclusive;
        continue;
      }
    }

    // Regular code fence or malformed proposal fence: keep verbatim without scanning HTML comments inside.
    flushProse();
    outSegments.push(lineTokens.slice(idx, endExclusive).join(''));
    idx = endExclusive;
  }

  flushProse();

  const proposals = Array.from(proposalsById.values());
  if (!strippedAny || proposals.length === 0) {
    return { cleanedBody: body, proposals: [] };
  }

  const cleanedBody = outSegments
    .join('')
    .replace(/\r\n/g, '\n')
    .replace(/[ \t]+\n/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();

  return { cleanedBody, proposals };
}

/**
 * Formats an embedded HTML comment marker matching `bridge-core::format_fix_proposal_marker`.
 * Escapes any literal `-->` inside JSON values as `--\u003e` so the comment never ends early.
 */
export function formatFlowFixProposalMarker(proposal: EmbeddedFlowProposalRef): string {
  const safeJson = JSON.stringify(proposal).replace(/-->/g, '--\\u003e');
  return `<!-- bridge-flow-proposal:${safeJson} -->`;
}

/**
 * Merges an initial embedded proposal ref with live hydrated server state from
 * `flowsApi.getFixProposal(id)` so the card renders immediately and upgrades cleanly.
 */
export function mergeEmbeddedAndHydratedProposal(
  embedded: EmbeddedFlowProposalRef,
  hydrated: FlowFixProposal | null,
): FlowFixProposal {
  if (hydrated) {
    return {
      ...hydrated,
      flow_name: hydrated.flow_name ?? embedded.flow_name ?? null,
      failed_step_id: hydrated.failed_step_id ?? embedded.failed_step_id ?? null,
      title: hydrated.title || embedded.title || 'Flow Fix Proposal',
      diagnosis: hydrated.diagnosis || embedded.diagnosis || '',
      ops: hydrated.ops.length > 0 ? hydrated.ops : (embedded.ops ?? []),
      status: normalizeProposalStatus(hydrated.status),
    };
  }

  return {
    id: embedded.id,
    project_slug: embedded.project_slug ?? '',
    flow_id: embedded.flow_id ?? '',
    flow_name: embedded.flow_name ?? null,
    run_id: embedded.run_id ?? '',
    thread_id: embedded.thread_id ?? null,
    failed_step_id: embedded.failed_step_id ?? null,
    title: embedded.title || 'Flow Fix Proposal',
    diagnosis: embedded.diagnosis || '',
    ops: embedded.ops ?? [],
    status: normalizeProposalStatus(embedded.status),
    dry_run_id: embedded.dry_run_id ?? null,
    dry_run_summary: embedded.dry_run_summary ?? null,
    applied_run_id: embedded.applied_run_id ?? null,
    created_by: embedded.created_by ?? null,
    created_at: embedded.created_at ?? '',
    updated_at: embedded.updated_at ?? '',
  };
}

function formatCompactValue(value: unknown, maxLen = 42): string {
  if (value === null) return 'null';
  if (value === undefined) return 'unset';
  if (typeof value === 'string') {
    const singleLine = value.replace(/\s+/g, ' ').trim();
    const clipped =
      singleLine.length > maxLen ? `${singleLine.slice(0, maxLen - 1)}…` : singleLine;
    return `"${clipped}"`;
  }
  if (typeof value === 'number' || typeof value === 'boolean') {
    return String(value);
  }
  if (Array.isArray(value)) {
    return `[${value.length} ${value.length === 1 ? 'item' : 'items'}]`;
  }
  if (isRecord(value)) {
    const keys = Object.keys(value);
    return `{${keys.slice(0, 2).join(', ')}${keys.length > 2 ? ', …' : ''}}`;
  }
  return String(value);
}

function summarizeWithEntries(withObj: Record<string, unknown> | undefined): string | undefined {
  if (!withObj) return undefined;
  const entries = Object.entries(withObj);
  if (entries.length === 0) return undefined;
  const shown = entries.slice(0, 3).map(([k, v]) => `${k}=${formatCompactValue(v, 36)}`);
  if (entries.length > 3) {
    shown.push(`+${entries.length - 3} more`);
  }
  return shown.join(', ');
}

function formatTargetLocation(
  index?: number | null,
  parentStepId?: string | null,
  lane?: string | null,
  afterStepId?: string | null,
): string | undefined {
  const parts: string[] = [];
  if (parentStepId) {
    parts.push(lane ? `in ${parentStepId}.${lane}` : `in ${parentStepId}`);
  } else if (lane) {
    parts.push(`in ${lane}`);
  }
  if (typeof afterStepId === 'string') {
    const cleanAfter = afterStepId.trim();
    parts.push(cleanAfter ? `after ${cleanAfter}` : 'at start');
  } else if (typeof index === 'number' && Number.isFinite(index) && index >= 0) {
    parts.push(`at #${index + 1}`);
  }
  return parts.length > 0 ? parts.join(' ') : undefined;
}

function extractBlockMetaFromMarkdown(markdown?: string): { id?: string; name?: string } {
  if (!markdown) return {};
  const idMatch = /^\s*id\s*:\s*["']?([^"'\r\n#]+)["']?/m.exec(markdown);
  const nameMatch = /^\s*name\s*:\s*["']?([^"'\r\n#]+)["']?/m.exec(markdown);
  return {
    id: idMatch?.[1]?.trim() || undefined,
    name: nameMatch?.[1]?.trim() || undefined,
  };
}

/**
 * Formats a single `FlowPatchOp` (supporting both TS schema and Rust `bridge-core` wire field
 * names) into a concise human-readable diff row:
 * `+ Insert step`, `~ Update step`, `⇅ Move step`, `- Remove step`, `✦ Update draft block`.
 */
export function summarizeProposalPatchOp(
  op: FlowPatchOp,
  index = 0,
): ProposalPatchOpSummary {
  const raw: Record<string, unknown> = isRecord(op) ? op : {};

  switch (op.op) {
    case 'insert_step': {
      const stepName = op.step?.name?.trim();
      const stepId = op.step?.id?.trim();
      const target = stepName
        ? stepId && stepId !== stepName
          ? `"${stepName}" (${stepId})`
          : `"${stepName}"`
        : stepId || 'step';
      const detailParts: string[] = [];
      if (op.step?.use) detailParts.push(op.step.use);
      const lane = op.lane ?? readOptionalString(raw, 'branch');
      const afterStepId =
        typeof raw.after_step_id === 'string' ? raw.after_step_id : undefined;
      const loc = formatTargetLocation(op.index, op.parent_step_id, lane, afterStepId);
      if (loc) detailParts.push(loc);
      return {
        index,
        kind: 'add',
        symbol: '+',
        label: `Insert step ${target}`,
        detail: detailParts.length > 0 ? detailParts.join(' · ') : undefined,
        stepId: stepId || undefined,
      };
    }

    case 'update_step': {
      const detailParts: string[] = [];
      if (op.name) detailParts.push(`name="${op.name}"`);
      if (op.use) detailParts.push(`block=${op.use}`);
      const withObj =
        op.with ?? (isRecord(raw.inputs) ? raw.inputs : undefined);
      const withPreview = summarizeWithEntries(withObj);
      if (withPreview) detailParts.push(withPreview);
      if (raw.retry_policy !== undefined && raw.retry_policy !== null) {
        detailParts.push('retry_policy');
      }
      if (typeof raw.dry_run_override === 'string' && raw.dry_run_override.trim()) {
        detailParts.push(`dry_run=${raw.dry_run_override.trim()}`);
      }
      if ('when' in raw && raw.when !== undefined) {
        detailParts.push(
          typeof raw.when === 'string' && raw.when.trim()
            ? `when=${formatCompactValue(raw.when, 32)}`
            : 'clear when',
        );
      }
      return {
        index,
        kind: 'update',
        symbol: '~',
        label: `Update step ${op.step_id}`,
        detail: detailParts.length > 0 ? detailParts.join(' · ') : undefined,
        stepId: op.step_id,
      };
    }

    case 'move_step': {
      const parentId =
        op.parent_step_id ?? readOptionalString(raw, 'target_parent_id');
      const lane = op.lane ?? readOptionalString(raw, 'branch');
      const afterStepId =
        typeof raw.after_step_id === 'string' ? raw.after_step_id : undefined;
      const toIndex =
        typeof op.to_index === 'number' && Number.isFinite(op.to_index)
          ? op.to_index
          : null;
      const loc = formatTargetLocation(toIndex, parentId, lane, afterStepId);
      return {
        index,
        kind: 'move',
        symbol: '⇅',
        label: `Move step ${op.step_id}`,
        detail: loc
          ? loc.startsWith('at ')
            ? `to ${loc.slice(3)}`
            : loc
          : undefined,
        stepId: op.step_id,
      };
    }

    case 'remove_step':
      return {
        index,
        kind: 'remove',
        symbol: '-',
        label: `Remove step ${op.step_id}`,
        stepId: op.step_id,
      };

    case 'upsert_draft_block': {
      const md =
        op.markdown ?? readOptionalString(raw, 'block_markdown');
      const mdMeta = extractBlockMetaFromMarkdown(md);
      const blockName = op.block?.name?.trim() || mdMeta.name;
      const blockId = op.block?.id?.trim() || mdMeta.id;
      return {
        index,
        kind: 'meta',
        symbol: '✦',
        label: blockName
          ? `Update draft block "${blockName}"`
          : blockId
            ? `Update draft block ${blockId}`
            : 'Update draft block',
        detail: blockName && blockId ? blockId : undefined,
      };
    }

    case 'remove_draft_block':
      return {
        index,
        kind: 'remove',
        symbol: '-',
        label: `Remove draft block ${op.block_id}`,
      };

    case 'set_trigger': {
      const detailParts: string[] = [];
      const triggerUse = op.use ?? readOptionalString(raw, 'trigger_id');
      if (triggerUse) detailParts.push(triggerUse);
      const withObj =
        op.with ?? (isRecord(raw.config) ? raw.config : undefined);
      const withPreview = summarizeWithEntries(withObj);
      if (withPreview) detailParts.push(withPreview);
      return {
        index,
        kind: 'update',
        symbol: '~',
        label: 'Update trigger',
        detail: detailParts.length > 0 ? detailParts.join(' · ') : undefined,
      };
    }

    case 'set_meta': {
      const fields: string[] = [];
      if (op.name !== undefined) fields.push(`name="${op.name}"`);
      if (op.description !== undefined) fields.push('description');
      if (op.enabled !== undefined) fields.push(op.enabled ? 'enabled' : 'disabled');
      if (op.tags !== undefined) fields.push(`tags (${op.tags.length})`);
      if (op.limits !== undefined) fields.push('limits');
      if (raw.concurrency !== undefined && raw.concurrency !== null) {
        fields.push('concurrency');
      }
      return {
        index,
        kind: 'meta',
        symbol: '✦',
        label: 'Update flow settings',
        detail: fields.length > 0 ? fields.join(' · ') : undefined,
      };
    }

    default: {
      const rawOp: unknown = op;
      const fallbackOp = isRecord(rawOp) && typeof rawOp.op === 'string' ? rawOp.op : 'patch';
      return {
        index,
        kind: 'meta',
        symbol: '✦',
        label: `Apply ${fallbackOp}`,
      };
    }
  }
}

export function summarizeProposalPatchOps(
  ops: ReadonlyArray<FlowPatchOp> | null | undefined,
): ProposalPatchOpSummary[] {
  if (!Array.isArray(ops) || ops.length === 0) return [];
  return ops.map((op, index) => summarizeProposalPatchOp(op, index));
}

export function formatPatchOpSummaryLine(summary: ProposalPatchOpSummary): string {
  return summary.detail
    ? `${summary.symbol} ${summary.label} (${summary.detail})`
    : `${summary.symbol} ${summary.label}`;
}

export function formatShortRunId(runId?: string | null): string {
  if (!runId) return '';
  const trimmed = runId.trim();
  if (trimmed.length <= 16) return trimmed;
  return `${trimmed.slice(0, 14)}…`;
}

function formatCompactDurationMs(durationMs?: number | null): string | null {
  if (typeof durationMs !== 'number' || !Number.isFinite(durationMs) || durationMs < 0) {
    return null;
  }
  if (durationMs < 1000) return `${Math.round(durationMs)}ms`;
  const secs = durationMs / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  return `${mins}m ${rem}s`;
}

function formatRunStateLabel(state: FlowRunState): string {
  switch (state) {
    case 'simulated':
      return 'Simulated';
    case 'succeeded':
      return 'Succeeded';
    case 'failed':
      return 'Failed';
    case 'waiting_approval':
      return 'Waiting Approval';
    case 'waiting_event':
      return 'Waiting Event';
    case 'running':
      return 'Running';
    case 'queued':
      return 'Queued';
    case 'cancelled':
      return 'Cancelled';
    default:
      return state;
  }
}

/**
 * Produces a concise interactive result summary for a completed Dry Run or Apply & Replay action.
 */
export function buildProposalRunVerdict(opts: {
  mode: 'dry_run' | 'apply';
  status: FlowFixProposalStatus;
  detail?: FlowRunDetail | null;
  summaryText?: string | null;
}): ProposalRunVerdictSummary {
  const { mode, status, detail, summaryText } = opts;
  const cleanSummary = summaryText?.trim() || null;

  if (detail) {
    const run = detail.run;
    const stepCount = detail.events.length;
    const failedEvent = detail.events.find((ev) => ev.state === 'failed');
    const errorMessage = run.error?.message || failedEvent?.error?.message || null;
    const duration = formatCompactDurationMs(run.duration_ms);
    const metaParts: string[] = [];
    if (stepCount > 0) {
      metaParts.push(`${stepCount} ${stepCount === 1 ? 'step' : 'steps'}`);
    }
    metaParts.push(formatRunStateLabel(run.status));
    if (duration) metaParts.push(duration);

    const isFailed = run.status === 'failed' || run.status === 'cancelled';
    const isWaiting = run.status === 'waiting_approval' || run.status === 'waiting_event';
    const tone: ProposalRunVerdictSummary['tone'] = isFailed
      ? 'danger'
      : isWaiting
        ? 'warning'
        : 'success';

    const headline =
      mode === 'dry_run'
        ? isFailed
          ? 'Dry-Run Failed'
          : 'Dry-Run Passed'
        : isFailed
          ? 'Applied · Replay Failed'
          : isWaiting
            ? 'Applied · Replay Waiting'
            : 'Applied & Replayed';

    return {
      tone,
      headline,
      metaLine: metaParts.join(' · '),
      summaryText: cleanSummary,
      errorMessage,
    };
  }

  if (mode === 'dry_run') {
    const failed = status === 'dry_run_failed';
    const passed = status === 'dry_run_passed' || status === 'applied';
    return {
      tone: failed ? 'danger' : passed ? 'success' : 'neutral',
      headline: failed ? 'Dry-Run Failed' : passed ? 'Dry-Run Passed' : 'Dry-Run Complete',
      metaLine: null,
      summaryText: cleanSummary,
      errorMessage: null,
    };
  }

  return {
    tone: 'success',
    headline: 'Applied & Replayed',
    metaLine: null,
    summaryText: cleanSummary,
    errorMessage: null,
  };
}
