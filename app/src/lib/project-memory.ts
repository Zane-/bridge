import type {
  AgentRole,
  MemoryAutoCapturePolicy,
  MemoryConfidence,
  MemoryEmbeddingStatus,
  MemoryExportFile,
  MemoryImportResponse,
  MemoryLink,
  MemoryLinkRel,
  MemoryRecallHit,
  MemoryRecallLogEntry,
  MemoryRecallMode,
  MemoryRecallResponse,
  MemoryScope,
  MemorySource,
  ProjectMemoriesCounts,
  ProjectMemoriesResponse,
  ProjectMemory,
  ProjectMemorySettings,
  SkillMode,
  UpdateProjectMemoryInput,
} from '../types/bridge';

export type MemoryBadgeTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger' | 'muted';

export type MemoryIconName =
  | 'pin'
  | 'sparkles'
  | 'layers'
  | 'archive'
  | 'user'
  | 'code-branch'
  | 'file'
  | 'check'
  | 'check-circle'
  | 'info'
  | 'alert'
  | 'shield'
  | 'clock'
  | 'terminal'
  | 'lock';

export type MemoryFilterMode = 'all' | MemoryRecallMode | 'needs_review';

export const MEMORY_RECALL_MODES: readonly MemoryRecallMode[] = [
  'pinned',
  'ambient',
  'indexed',
  'hidden',
];

export const MEMORY_AUTO_CAPTURE_POLICIES: readonly MemoryAutoCapturePolicy[] = [
  'agent_discretion',
  'require_approval',
  'disabled',
];

export const BUILTIN_MEMORY_KINDS = [
  'preference',
  'decision',
  'architecture',
  'workflow',
  'gotcha',
  'glossary',
  'person',
  'checkpoint',
  'playbook',
] as const;

export type BuiltinMemoryKind = (typeof BUILTIN_MEMORY_KINDS)[number];

export const MEMORY_LINK_RELS: readonly MemoryLinkRel[] = [
  'relates_to',
  'supersedes',
  'contradicts',
  'evidence',
];

export const MEMORY_SKILL_MODES: readonly SkillMode[] = [
  'build',
  'review',
  'plan',
  'health_check',
];

export const CHARS_PER_ESTIMATED_TOKEN = 4;
export const DEFAULT_PINNED_TOKEN_BUDGET = 10_000;
export const DEFAULT_PINNED_CHAR_BUDGET = 40_000;
export const DEFAULT_AUTO_CAPTURE_POLICY: MemoryAutoCapturePolicy = 'agent_discretion';
export const DEFAULT_AUTO_CAPTURE_MAX_PER_TURN = 2;

export const MEMORY_LIMITS = {
  titleMax: 160,
  slugMax: 80,
  bodyMax: 16_000,
  maxConcepts: 24,
  maxConceptLen: 48,
  maxTriggers: 24,
  pinnedBudgetMin: 500,
  pinnedBudgetMax: 60_000,
  ambientBudgetMin: 500,
  ambientBudgetMax: 12_000,
  topKMin: 1,
  topKMax: 20,
  minSimBpsMin: 1_000,
  minSimBpsMax: 9_500,
  autoCaptureMaxPerTurnMin: 1,
  autoCaptureMaxPerTurnMax: 5,
} as const;

export const DEFAULT_MEMORY_SETTINGS: Omit<ProjectMemorySettings, 'project_slug' | 'updated_at'> = {
  pinned_char_budget: DEFAULT_PINNED_CHAR_BUDGET,
  ambient_char_budget: 4_000,
  ambient_top_k: 5,
  min_similarity_bps: 3_500,
  require_pin_approval: true,
  mirror_to_disk: false,
  auto_capture_policy: DEFAULT_AUTO_CAPTURE_POLICY,
  auto_capture_max_per_turn: DEFAULT_AUTO_CAPTURE_MAX_PER_TURN,
  embedding_provider: null,
  embedding_model: null,
};

export interface RecallModeMeta {
  mode: MemoryRecallMode;
  label: string;
  shortLabel: string;
  description: string;
  tone: MemoryBadgeTone;
  icon: MemoryIconName;
  sortRank: number;
}

const RECALL_MODE_META: Record<MemoryRecallMode, RecallModeMeta> = {
  pinned: {
    mode: 'pinned',
    label: 'Pinned',
    shortLabel: 'Pinned',
    description: 'Always injected into matching agent turns within the pinned char budget.',
    tone: 'accent',
    icon: 'pin',
    sortRank: 0,
  },
  ambient: {
    mode: 'ambient',
    label: 'Ambient',
    shortLabel: 'Ambient',
    description: 'Automatically recalled by hybrid semantic + lexical search when relevant.',
    tone: 'success',
    icon: 'sparkles',
    sortRank: 1,
  },
  indexed: {
    mode: 'indexed',
    label: 'Indexed',
    shortLabel: 'Indexed',
    description: 'Listed in the compact concept index for on-demand agent lookup.',
    tone: 'neutral',
    icon: 'layers',
    sortRank: 2,
  },
  hidden: {
    mode: 'hidden',
    label: 'Hidden',
    shortLabel: 'Hidden',
    description: 'Archived or superseded; excluded from automatic recall and prompts.',
    tone: 'muted',
    icon: 'archive',
    sortRank: 3,
  },
};

export function formatRecallModeMeta(mode: string | null | undefined): RecallModeMeta {
  if (mode === 'pinned' || mode === 'ambient' || mode === 'indexed' || mode === 'hidden') {
    return RECALL_MODE_META[mode];
  }
  return RECALL_MODE_META.ambient;
}

export interface MemorySourceMeta {
  source: MemorySource;
  label: string;
  tone: MemoryBadgeTone;
  icon: MemoryIconName;
}

const MEMORY_SOURCE_META: Record<MemorySource, MemorySourceMeta> = {
  human: { source: 'human', label: 'Human', tone: 'accent', icon: 'user' },
  agent: { source: 'agent', label: 'Agent', tone: 'neutral', icon: 'sparkles' },
  repo: { source: 'repo', label: 'Repo', tone: 'success', icon: 'code-branch' },
  import: { source: 'import', label: 'Import', tone: 'neutral', icon: 'file' },
};

export function formatMemorySourceMeta(source: string | null | undefined): MemorySourceMeta {
  if (source === 'human' || source === 'agent' || source === 'repo' || source === 'import') {
    return MEMORY_SOURCE_META[source];
  }
  return MEMORY_SOURCE_META.human;
}

export interface MemoryConfidenceMeta {
  confidence: MemoryConfidence;
  label: string;
  tone: MemoryBadgeTone;
  icon: MemoryIconName;
}

const MEMORY_CONFIDENCE_META: Record<MemoryConfidence, MemoryConfidenceMeta> = {
  confirmed: { confidence: 'confirmed', label: 'Confirmed', tone: 'success', icon: 'check' },
  inferred: { confidence: 'inferred', label: 'Inferred', tone: 'neutral', icon: 'info' },
  needs_review: { confidence: 'needs_review', label: 'Needs review', tone: 'warning', icon: 'alert' },
};

export function formatMemoryConfidenceMeta(
  confidence: string | null | undefined,
): MemoryConfidenceMeta {
  if (
    confidence === 'confirmed' ||
    confidence === 'inferred' ||
    confidence === 'needs_review'
  ) {
    return MEMORY_CONFIDENCE_META[confidence];
  }
  return MEMORY_CONFIDENCE_META.confirmed;
}

export interface MemoryKindMeta {
  kind: string;
  label: string;
  tone: MemoryBadgeTone;
  icon: MemoryIconName;
  description: string;
}

const BUILTIN_KIND_META: Record<BuiltinMemoryKind, MemoryKindMeta> = {
  preference: {
    kind: 'preference',
    label: 'Preference',
    tone: 'neutral',
    icon: 'user',
    description: 'Team and owner workflow or style preferences.',
  },
  decision: {
    kind: 'decision',
    label: 'Decision',
    tone: 'neutral',
    icon: 'check-circle',
    description: 'Durable technical or product decision and its rationale.',
  },
  architecture: {
    kind: 'architecture',
    label: 'Architecture',
    tone: 'neutral',
    icon: 'layers',
    description: 'System boundaries, invariants, and component contracts.',
  },
  workflow: {
    kind: 'workflow',
    label: 'Workflow',
    tone: 'neutral',
    icon: 'code-branch',
    description: 'Build, release, review, or repository process rules.',
  },
  gotcha: {
    kind: 'gotcha',
    label: 'Gotcha',
    tone: 'warning',
    icon: 'alert',
    description: 'Known pitfall, edge case, or subtle footgun to avoid.',
  },
  glossary: {
    kind: 'glossary',
    label: 'Glossary',
    tone: 'neutral',
    icon: 'file',
    description: 'Project-specific terminology and canonical definitions.',
  },
  person: {
    kind: 'person',
    label: 'Person',
    tone: 'neutral',
    icon: 'user',
    description: 'Ownership, contacts, and review responsibility.',
  },
  checkpoint: {
    kind: 'checkpoint',
    label: 'Checkpoint',
    tone: 'accent',
    icon: 'clock',
    description: 'Living compacted workstream state for seamless cross-session handoff.',
  },
  playbook: {
    kind: 'playbook',
    label: 'Playbook',
    tone: 'success',
    icon: 'terminal',
    description: 'Verified root-cause debugging steps, fix pattern, and regression checks.',
  },
};

export const MEMORY_KIND_TEMPLATES: Partial<Record<BuiltinMemoryKind, string>> = {
  checkpoint: [
    '## Goal',
    '- ',
    '',
    '## Current State',
    '- ',
    '',
    '## Key Decisions',
    '- ',
    '',
    '## Touched Files & Symbols',
    '- ',
    '',
    '## Open Risks',
    '- ',
    '',
    '## Next Steps',
    '- ',
  ].join('\n'),
  playbook: [
    '## Symptom & Error Signatures',
    '- ',
    '',
    '## Verified Root Cause',
    '- ',
    '',
    '## Diagnostic Steps',
    '1. ',
    '',
    '## Fix Pattern',
    '- ',
    '',
    '## Regression Tests',
    '- ',
  ].join('\n'),
};

export function getMemoryKindTemplate(kind: string | null | undefined): string | null {
  const lower = (kind ?? '').trim().toLowerCase();
  if (lower in MEMORY_KIND_TEMPLATES) {
    return MEMORY_KIND_TEMPLATES[lower as BuiltinMemoryKind] ?? null;
  }
  return null;
}

export function isMemoryKindTemplateBody(body: string): boolean {
  const trimmed = body.trim();
  if (!trimmed) return false;
  for (const tpl of Object.values(MEMORY_KIND_TEMPLATES)) {
    if (tpl && trimmed === tpl.trim()) return true;
  }
  return false;
}

export function applyMemoryKindTemplate(
  currentBody: string,
  kind: string | null | undefined,
  mode: 'prefill' | 'insert',
): string {
  const template = getMemoryKindTemplate(kind);
  if (!template) return currentBody;
  if (!currentBody.trim()) return template;
  if (mode === 'prefill') {
    return isMemoryKindTemplateBody(currentBody) ? template : currentBody;
  }
  if (currentBody.trim() === template.trim()) return currentBody;
  return `${currentBody.trimEnd()}\n\n${template}`;
}

export function formatMemoryKindLabel(kind: string | null | undefined): string {
  const raw = (kind ?? '').trim();
  if (!raw) return 'Note';
  const lower = raw.toLowerCase();
  if (lower in BUILTIN_KIND_META) {
    return BUILTIN_KIND_META[lower as BuiltinMemoryKind].label;
  }
  const stripped = lower.startsWith('custom:') ? raw.slice('custom:'.length).trim() : raw;
  if (!stripped) return 'Custom';
  return stripped
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ');
}

export function formatMemoryKindMeta(kind: string | null | undefined): MemoryKindMeta {
  const raw = (kind ?? '').trim();
  const lower = raw.toLowerCase();
  if (lower in BUILTIN_KIND_META) {
    return BUILTIN_KIND_META[lower as BuiltinMemoryKind];
  }
  return {
    kind: raw || 'note',
    label: formatMemoryKindLabel(raw),
    tone: 'neutral',
    icon: 'file',
    description: 'Custom project memory category.',
  };
}

export interface AutoCapturePolicyMeta {
  policy: MemoryAutoCapturePolicy;
  label: string;
  shortLabel: string;
  description: string;
  tone: MemoryBadgeTone;
  icon: MemoryIconName;
}

const AUTO_CAPTURE_POLICY_META: Record<MemoryAutoCapturePolicy, AutoCapturePolicyMeta> = {
  agent_discretion: {
    policy: 'agent_discretion',
    label: 'Agent Discretion',
    shortLabel: 'Agent Discretion',
    description: 'Agents auto-save ambient facts, checkpoints, and playbooks at turn end.',
    tone: 'success',
    icon: 'sparkles',
  },
  require_approval: {
    policy: 'require_approval',
    label: 'Require Approval',
    shortLabel: 'Require Approval',
    description: 'Even ambient auto-captures stage in Needs Review until an admin approves.',
    tone: 'warning',
    icon: 'shield',
  },
  disabled: {
    policy: 'disabled',
    label: 'Disabled',
    shortLabel: 'Disabled',
    description: 'Manual and explicit remember only — post-turn auto-capture is off.',
    tone: 'muted',
    icon: 'lock',
  },
};

export function normalizeAutoCapturePolicy(raw: unknown): MemoryAutoCapturePolicy {
  if (typeof raw === 'string') {
    const clean = raw.trim().toLowerCase();
    if (clean === 'agent_discretion' || clean === 'require_approval' || clean === 'disabled') {
      return clean;
    }
  }
  return DEFAULT_AUTO_CAPTURE_POLICY;
}

export function normalizeAutoCaptureMaxPerTurn(raw: unknown): number {
  if (typeof raw === 'number' && Number.isFinite(raw)) {
    return Math.max(
      MEMORY_LIMITS.autoCaptureMaxPerTurnMin,
      Math.min(MEMORY_LIMITS.autoCaptureMaxPerTurnMax, Math.round(raw)),
    );
  }
  return DEFAULT_AUTO_CAPTURE_MAX_PER_TURN;
}

export function formatAutoCapturePolicyMeta(
  policy: string | null | undefined,
): AutoCapturePolicyMeta {
  return AUTO_CAPTURE_POLICY_META[normalizeAutoCapturePolicy(policy)];
}

export type NeedsReviewReason = 'pinned_budget_blocked' | 'auto_captured' | 'pin_proposal';

export interface NeedsReviewReasonMeta {
  reason: NeedsReviewReason;
  label: string;
  badgeLabel: string;
  tone: MemoryBadgeTone;
  icon: MemoryIconName;
  requestedRecallMode: 'pinned' | 'ambient';
  approvalId: string | null;
}

export function classifyNeedsReviewReason(
  memory: Pick<ProjectMemory, 'meta'> | null | undefined,
): NeedsReviewReason {
  const meta = memory?.meta ?? {};
  if (meta.pinned_budget_blocked === true) {
    return 'pinned_budget_blocked';
  }
  if (meta.auto_captured === true && meta.requested_recall_mode !== 'pinned') {
    return 'auto_captured';
  }
  return 'pin_proposal';
}

export function formatNeedsReviewReasonMeta(
  memory: Pick<ProjectMemory, 'meta'> | null | undefined,
): NeedsReviewReasonMeta {
  const meta = memory?.meta ?? {};
  const reason = classifyNeedsReviewReason(memory);
  const approvalId =
    typeof meta.pinned_budget_approval_id === 'string' && meta.pinned_budget_approval_id.trim()
      ? meta.pinned_budget_approval_id.trim()
      : null;

  if (reason === 'pinned_budget_blocked') {
    return {
      reason,
      label: 'Pinned budget full',
      badgeLabel: 'Budget Full',
      tone: 'danger',
      icon: 'alert',
      requestedRecallMode: 'pinned',
      approvalId,
    };
  }
  if (reason === 'auto_captured') {
    return {
      reason,
      label: 'Auto-captured · Needs Approval',
      badgeLabel: 'Auto-Captured',
      tone: 'accent',
      icon: 'sparkles',
      requestedRecallMode: 'ambient',
      approvalId: null,
    };
  }
  return {
    reason,
    label: 'Pin requested',
    badgeLabel: 'Pin Request',
    tone: 'warning',
    icon: 'pin',
    requestedRecallMode: 'pinned',
    approvalId: null,
  };
}

export function slugifyMemoryText(input: string, maxLen: number = MEMORY_LIMITS.slugMax): string {
  const cleaned = input
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return cleaned.slice(0, Math.max(1, maxLen)).replace(/-+$/g, '');
}

export function normalizeMemoryKindInput(raw: string): string {
  const trimmed = raw.trim().toLowerCase();
  if (!trimmed) return 'decision';
  if ((BUILTIN_MEMORY_KINDS as readonly string[]).includes(trimmed)) {
    return trimmed;
  }
  const stripped = trimmed.startsWith('custom:') ? trimmed.slice('custom:'.length) : trimmed;
  const slug = slugifyMemoryText(stripped, 48);
  return slug ? `custom:${slug}` : 'decision';
}

export function normalizeConceptList(raw: ReadonlyArray<string>): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const entry of raw) {
    const clean = entry
      .trim()
      .toLowerCase()
      .replace(/\s+/g, '-')
      .replace(/[^a-z0-9._/-]/g, '')
      .slice(0, MEMORY_LIMITS.maxConceptLen);
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    out.push(clean);
    if (out.length >= MEMORY_LIMITS.maxConcepts) break;
  }
  return out;
}

export function normalizeTriggerList(raw: ReadonlyArray<string>): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const entry of raw) {
    const clean = entry.trim();
    if (!clean) continue;
    const key = clean.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(clean);
    if (out.length >= MEMORY_LIMITS.maxTriggers) break;
  }
  return out;
}

export function parseCsvTokens(raw: string): string[] {
  return raw
    .split(/[,\n]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

// ---------------------------------------------------------------------------
// RBAC helpers (aligned with crates/bridge-server/src/access.rs & routes/memories.rs)
// ---------------------------------------------------------------------------

export interface MemoryCallerLike {
  role?: AgentRole | null;
  agent_id?: string | null;
}

export function isRepoManagedMemory(
  memory: Pick<ProjectMemory, 'id' | 'source'> | null | undefined,
): boolean {
  if (!memory) return false;
  return memory.source === 'repo' || memory.id.trim().startsWith('repo:');
}

export function canManageMemorySettings(role: AgentRole | null | undefined): boolean {
  return role === 'admin';
}

export function canPinMemory(role: AgentRole | null | undefined): boolean {
  return role === 'admin';
}

export function canApprovePinnedMemory(role: AgentRole | null | undefined): boolean {
  return role === 'admin';
}

export function canImportMemories(role: AgentRole | null | undefined): boolean {
  return role === 'admin';
}

export function canWriteMemories(role: AgentRole | null | undefined): boolean {
  return role === 'admin' || role === 'agent';
}

export function canDeleteMemory(
  role: AgentRole | null | undefined,
  memory?: Pick<ProjectMemory, 'id' | 'source'> | null,
): boolean {
  if (role !== 'admin') return false;
  if (memory === undefined) return true;
  if (!memory) return false;
  return !isRepoManagedMemory(memory);
}

export function canEditMemory(
  caller: MemoryCallerLike | null | undefined,
  memory: Pick<ProjectMemory, 'id' | 'source' | 'recall' | 'author_id'> | null | undefined,
): boolean {
  if (!canWriteMemories(caller?.role)) return false;
  if (!memory) return true;
  if (caller?.role === 'admin') return true;
  if (isRepoManagedMemory(memory)) return false;
  if (memory.recall === 'pinned') return false;
  const callerId = caller?.agent_id?.trim().toLowerCase() ?? '';
  const authorId = memory.author_id?.trim().toLowerCase() ?? '';
  return callerId.length > 0 && authorId.length > 0 && callerId === authorId;
}

export function canSwitchMemoryRecall(
  caller: MemoryCallerLike | null | undefined,
  memory: Pick<ProjectMemory, 'id' | 'source' | 'recall' | 'author_id'> | null | undefined,
  targetMode?: MemoryRecallMode,
): boolean {
  if (!memory) return false;
  if (!canEditMemory(caller, memory)) return false;
  if (targetMode === 'pinned' && !canPinMemory(caller?.role)) return false;
  return true;
}

export function buildQuickRecallSwitchPatch(
  memory: Pick<ProjectMemory, 'id' | 'source' | 'confidence'>,
  nextMode: MemoryRecallMode,
  canApprove: boolean,
): UpdateProjectMemoryInput {
  if (!canApprove || isRepoManagedMemory(memory) || memory.confidence !== 'needs_review') {
    return { recall: nextMode };
  }
  if (nextMode === 'pinned') {
    return { recall: nextMode, approve_pin: true, confidence: 'confirmed' };
  }
  return { recall: nextMode, confidence: 'confirmed' };
}

export function resolveMemoryProjectSlug(
  ...candidates: Array<string | null | undefined>
): string {
  for (const candidate of candidates) {
    const trimmed = candidate?.trim();
    if (trimmed) return trimmed;
  }
  return '';
}

export interface MemoryImportOutcome {
  status: 'success' | 'partial' | 'skipped' | 'failed';
  created: number;
  updated: number;
  skipped: number;
  errors: string[];
  errorText: string | null;
  summary: string | null;
  toastMessage: string;
  toastTone: 'success' | 'warning' | 'danger' | 'info';
  clearInputs: boolean;
  shouldRefresh: boolean;
}

export function classifyMemoryImportOutcome(
  res: MemoryImportResponse | null | undefined,
): MemoryImportOutcome {
  const created =
    typeof res?.created === 'number' && Number.isFinite(res.created)
      ? Math.max(0, Math.floor(res.created))
      : typeof res?.imported === 'number' && Number.isFinite(res.imported)
        ? Math.max(0, Math.floor(res.imported))
        : Array.isArray(res?.memories)
          ? res.memories.length
          : 0;
  const updated =
    typeof res?.updated === 'number' && Number.isFinite(res.updated)
      ? Math.max(0, Math.floor(res.updated))
      : 0;
  const skipped =
    typeof res?.skipped === 'number' && Number.isFinite(res.skipped)
      ? Math.max(0, Math.floor(res.skipped))
      : 0;
  const errors = Array.isArray(res?.errors)
    ? res.errors.map((e) => (typeof e === 'string' ? e.trim() : String(e).trim())).filter(Boolean)
    : [];
  const applied = created + updated;

  if (errors.length > 0 && applied === 0) {
    const errWord = errors.length === 1 ? 'error' : 'errors';
    const toastMessage =
      skipped > 0
        ? `Import failed (${errors.length} ${errWord}, ${skipped} skipped)`
        : `Import failed (${errors.length} ${errWord})`;
    return {
      status: 'failed',
      created,
      updated,
      skipped,
      errors,
      errorText: errors.join('\n'),
      summary: null,
      toastMessage,
      toastTone: 'danger',
      clearInputs: false,
      shouldRefresh: false,
    };
  }

  if (errors.length > 0 && applied > 0) {
    const errWord = errors.length === 1 ? 'error' : 'errors';
    const parts = [`Imported ${created}`];
    if (updated > 0) parts.push(`updated ${updated}`);
    if (skipped > 0) parts.push(`skipped ${skipped}`);
    parts.push(`${errors.length} ${errWord}`);
    const summary = parts.join(' · ');
    return {
      status: 'partial',
      created,
      updated,
      skipped,
      errors,
      errorText: errors.join('\n'),
      summary,
      toastMessage: `Partial import: ${summary}`,
      toastTone: 'warning',
      clearInputs: false,
      shouldRefresh: true,
    };
  }

  if (applied === 0 && skipped > 0) {
    const memWord = skipped === 1 ? 'memory' : 'memories';
    const summary = `Skipped ${skipped} existing ${memWord}`;
    return {
      status: 'skipped',
      created,
      updated,
      skipped,
      errors,
      errorText: null,
      summary,
      toastMessage: summary,
      toastTone: 'info',
      clearInputs: false,
      shouldRefresh: false,
    };
  }

  if (applied === 0) {
    return {
      status: 'failed',
      created,
      updated,
      skipped,
      errors,
      errorText: 'No memories were imported.',
      summary: null,
      toastMessage: 'No memories were imported',
      toastTone: 'warning',
      clearInputs: false,
      shouldRefresh: false,
    };
  }

  const parts = [`Imported ${created}`];
  if (updated > 0) parts.push(`updated ${updated}`);
  if (skipped > 0) parts.push(`skipped ${skipped}`);
  const summary = parts.join(' · ');
  return {
    status: 'success',
    created,
    updated,
    skipped,
    errors,
    errorText: null,
    summary,
    toastMessage: summary,
    toastTone: 'success',
    clearInputs: true,
    shouldRefresh: true,
  };
}

export function allowedRecallModesForRole(
  role: AgentRole | null | undefined,
  currentMode?: MemoryRecallMode | null,
): MemoryRecallMode[] {
  if (role === 'admin') return ['pinned', 'ambient', 'indexed', 'hidden'];
  const base: MemoryRecallMode[] = ['ambient', 'indexed', 'hidden'];
  if (currentMode === 'pinned') {
    return ['pinned', ...base];
  }
  return base;
}

// ---------------------------------------------------------------------------
// Budget, token estimation, summary, and health formatting
// ---------------------------------------------------------------------------

export function estimateMemoryTokens(chars: number): number {
  if (!Number.isFinite(chars) || chars <= 0) return 0;
  return Math.ceil(chars / CHARS_PER_ESTIMATED_TOKEN);
}

export function estimateMemoryItemTokens(
  memory: Pick<ProjectMemory, 'title' | 'body'> | null | undefined,
): number {
  if (!memory) return 0;
  const titleLen = typeof memory.title === 'string' ? memory.title.length : 0;
  const bodyLen = typeof memory.body === 'string' ? memory.body.length : 0;
  return estimateMemoryTokens(titleLen + bodyLen);
}

function formatShortTokens(tokens: number): string {
  const safe = Math.max(0, Math.round(Number.isFinite(tokens) ? tokens : 0));
  if (safe < 1_000) return String(safe);
  const roundedTenths = Math.round((safe / 1_000) * 10) / 10;
  const formatted = Number.isInteger(roundedTenths)
    ? String(roundedTenths)
    : roundedTenths.toFixed(1).replace(/\.0$/, '');
  return `${formatted}k`;
}

export function formatTokenCount(tokens: number, budgetTokens?: number): string {
  if (budgetTokens !== undefined) {
    return `~${formatShortTokens(tokens)} / ${formatShortTokens(budgetTokens)} tokens`;
  }
  return `~${formatShortTokens(tokens)} tokens`;
}

export interface PinnedBudgetMetrics {
  used: number;
  budget: number;
  tokensUsed: number;
  tokenBudget: number;
  overflowTokens: number;
  ratio: number;
  percent: number;
  overflowChars: number;
  level: 'ok' | 'warning' | 'overflow';
  /** Token-first display label, e.g. "~2,400 / 10,000 tokens (24%)" */
  tokenLabel: string;
  /** Compact token summary, e.g. "~2.4k / 10k tokens" */
  compactTokenLabel: string;
  /** Secondary character count detail, e.g. "9,600 / 40,000 chars (24%)" */
  charLabel: string;
  /** Character-level label preserved for backwards compatibility. */
  label: string;
}

export function computePinnedBudgetMetrics(
  pinnedCharsUsed: number,
  pinnedCharBudget: number,
  opts?: {
    pinnedTokenCount?: number | null;
    pinnedTokenBudget?: number | null;
  },
): PinnedBudgetMetrics {
  const used = Math.max(0, Math.round(Number.isFinite(pinnedCharsUsed) ? pinnedCharsUsed : 0));
  const budget = Math.max(
    1,
    Math.round(
      Number.isFinite(pinnedCharBudget) && pinnedCharBudget > 0
        ? pinnedCharBudget
        : DEFAULT_MEMORY_SETTINGS.pinned_char_budget,
    ),
  );
  const tokensUsed =
    typeof opts?.pinnedTokenCount === 'number' &&
    Number.isFinite(opts.pinnedTokenCount) &&
    opts.pinnedTokenCount >= 0
      ? Math.round(opts.pinnedTokenCount)
      : estimateMemoryTokens(used);
  const tokenBudget =
    typeof opts?.pinnedTokenBudget === 'number' &&
    Number.isFinite(opts.pinnedTokenBudget) &&
    opts.pinnedTokenBudget > 0
      ? Math.round(opts.pinnedTokenBudget)
      : estimateMemoryTokens(budget);

  const charRatio = used / budget;
  const tokenRatio = tokenBudget > 0 ? tokensUsed / tokenBudget : charRatio;
  const ratio = Math.max(charRatio, tokenRatio);
  const percent = Math.round(tokenRatio * 100);
  const overflowChars = Math.max(0, used - budget);
  const overflowTokens = Math.max(0, tokensUsed - tokenBudget);
  const level: PinnedBudgetMetrics['level'] =
    overflowChars > 0 || overflowTokens > 0 ? 'overflow' : ratio >= 0.8 ? 'warning' : 'ok';

  const charPercent = Math.round(charRatio * 100);
  const charLabel =
    overflowChars > 0
      ? `${used.toLocaleString()} / ${budget.toLocaleString()} chars (+${overflowChars.toLocaleString()} over)`
      : `${used.toLocaleString()} / ${budget.toLocaleString()} chars (${charPercent}%)`;
  const tokenLabel =
    overflowTokens > 0
      ? `~${tokensUsed.toLocaleString()} / ${tokenBudget.toLocaleString()} tokens (+${overflowTokens.toLocaleString()} over)`
      : `~${tokensUsed.toLocaleString()} / ${tokenBudget.toLocaleString()} tokens (${percent}%)`;
  const compactTokenLabel = formatTokenCount(tokensUsed, tokenBudget);

  return {
    used,
    budget,
    tokensUsed,
    tokenBudget,
    overflowTokens,
    ratio,
    percent,
    overflowChars,
    level,
    tokenLabel,
    compactTokenLabel,
    charLabel,
    label: charLabel,
  };
}

export function rankPinnedEvictionCandidates(
  memories: ReadonlyArray<ProjectMemory>,
  excludeMemoryId?: string | null,
): ProjectMemory[] {
  return memories
    .filter(
      (m) =>
        m.recall === 'pinned' &&
        m.confidence !== 'needs_review' &&
        (!excludeMemoryId || m.id !== excludeMemoryId),
    )
    .sort((a, b) => {
      const aRepo = isRepoManagedMemory(a) ? 1 : 0;
      const bRepo = isRepoManagedMemory(b) ? 1 : 0;
      if (aRepo !== bRepo) return aRepo - bRepo;
      if (a.priority !== b.priority) return a.priority - b.priority;
      const updatedCmp = (a.updated_at || '').localeCompare(b.updated_at || '');
      if (updatedCmp !== 0) return updatedCmp;
      return estimateMemoryItemTokens(b) - estimateMemoryItemTokens(a);
    });
}

export function formatMemorySummaryLine(counts: ProjectMemoriesCounts | null | undefined): string {
  if (!counts) return 'Pinned rules & ambient recall shared across agents';
  const total = counts.pinned + counts.ambient + counts.indexed + counts.hidden;
  if (total === 0) return 'No memories yet — save rules, gotchas, and decisions';
  const parts: string[] = [];
  if (counts.pinned > 0 || counts.ambient > 0) {
    parts.push(`${counts.pinned} pinned`);
    parts.push(`${counts.ambient} ambient`);
  }
  if (counts.indexed > 0) {
    parts.push(`${counts.indexed} indexed`);
  }
  if (parts.length === 0 && counts.hidden > 0) {
    parts.push(`${counts.hidden} hidden`);
  }
  return parts.join(' · ');
}

export interface EmbeddingStatusDisplay {
  label: string;
  tone: MemoryBadgeTone;
  icon: MemoryIconName;
  isHybrid: boolean;
  needsReindex: boolean;
}

export function formatEmbeddingStatusDisplay(
  status: MemoryEmbeddingStatus | null | undefined,
): EmbeddingStatusDisplay {
  if (!status || !status.available || status.mode === 'lexical_fallback') {
    return {
      label: 'Lexical fallback',
      tone: 'warning',
      icon: 'alert',
      isHybrid: false,
      needsReindex: false,
    };
  }
  const providerRaw = status.provider?.trim() || 'Embeddings';
  const providerLabel =
    providerRaw.toLowerCase() === 'ollama'
      ? 'Ollama'
      : providerRaw.toLowerCase() === 'openai'
        ? 'OpenAI'
        : providerRaw.charAt(0).toUpperCase() + providerRaw.slice(1);
  const modelPart = status.model?.trim() ? ` · ${status.model.trim()}` : '';
  const embedded = Math.max(0, status.embedded_count ?? 0);
  const total = Math.max(0, status.total_embeddable ?? 0);
  const countPart = total > 0 ? ` · ${embedded}/${total}` : '';
  const needsReindex = total > embedded;

  return {
    label: `${providerLabel}${modelPart}${countPart}`,
    tone: needsReindex ? 'accent' : 'success',
    icon: needsReindex ? 'clock' : 'check',
    isHybrid: true,
    needsReindex,
  };
}

export function formatSimilarityPercent(value: number, fromBps = false): string {
  if (!Number.isFinite(value)) return '0%';
  const pct = fromBps ? value / 100 : value * 100;
  return `${Math.round(Math.max(0, Math.min(100, pct)))}%`;
}

export function formatRecallTelemetry(
  recallCount: number,
  lastRecalledAt?: string | null,
  relativeFormatter?: (iso: string) => string,
): string {
  const count = Math.max(0, Math.floor(Number.isFinite(recallCount) ? recallCount : 0));
  if (count === 0) return 'Not recalled yet';
  const base = `Recalled ${count}×`;
  if (!lastRecalledAt) return base;
  const rel = relativeFormatter ? relativeFormatter(lastRecalledAt) : lastRecalledAt;
  return rel ? `${base} · ${rel}` : base;
}

// ---------------------------------------------------------------------------
// Filtering, sorting & facets
// ---------------------------------------------------------------------------

export interface MemoryListFilter {
  mode?: MemoryFilterMode;
  kind?: string;
  concept?: string;
  query?: string;
}

export function filterAndSortMemories(
  memories: ReadonlyArray<ProjectMemory>,
  filter: MemoryListFilter = {},
): ProjectMemory[] {
  const mode = filter.mode ?? 'all';
  const kindNeedle = (filter.kind ?? '').trim().toLowerCase();
  const conceptNeedle = (filter.concept ?? '').trim().toLowerCase();
  const queryNeedle = (filter.query ?? '').trim().toLowerCase();

  const filtered = memories.filter((m) => {
    if (mode === 'needs_review') {
      if (m.confidence !== 'needs_review') return false;
    } else if (mode !== 'all' && m.recall !== mode) {
      return false;
    }

    if (kindNeedle && kindNeedle !== 'all' && m.kind.toLowerCase() !== kindNeedle) {
      return false;
    }

    if (
      conceptNeedle &&
      conceptNeedle !== 'all' &&
      !m.concepts.some((c) => c.toLowerCase() === conceptNeedle)
    ) {
      return false;
    }

    if (queryNeedle) {
      const hay = [
        m.title,
        m.slug,
        m.body,
        m.kind,
        formatMemoryKindLabel(m.kind),
        m.author_id,
        m.repo_path ?? '',
        ...m.concepts,
        ...m.triggers,
        ...m.scope.agents,
      ]
        .join('\n')
        .toLowerCase();
      if (!hay.includes(queryNeedle)) return false;
    }

    return true;
  });

  return filtered.sort((a, b) => {
    const aReview = a.confidence === 'needs_review' ? 0 : 1;
    const bReview = b.confidence === 'needs_review' ? 0 : 1;
    if (aReview !== bReview) return aReview - bReview;

    const modeCmp = formatRecallModeMeta(a.recall).sortRank - formatRecallModeMeta(b.recall).sortRank;
    if (modeCmp !== 0) return modeCmp;

    if (a.priority !== b.priority) return b.priority - a.priority;

    const updatedCmp = (b.updated_at || '').localeCompare(a.updated_at || '');
    if (updatedCmp !== 0) return updatedCmp;

    return a.slug.localeCompare(b.slug);
  });
}

export interface MemoryFacetCount {
  id: string;
  label: string;
  count: number;
}

export interface MemoryFacets {
  modes: Record<MemoryFilterMode, number>;
  kinds: MemoryFacetCount[];
  concepts: MemoryFacetCount[];
}

export function collectMemoryFacets(memories: ReadonlyArray<ProjectMemory>): MemoryFacets {
  const modes: Record<MemoryFilterMode, number> = {
    all: memories.length,
    pinned: 0,
    ambient: 0,
    indexed: 0,
    hidden: 0,
    needs_review: 0,
  };
  const kindCounts = new Map<string, number>();
  const conceptCounts = new Map<string, number>();

  for (const m of memories) {
    if (m.recall in modes) {
      modes[m.recall] += 1;
    }
    if (m.confidence === 'needs_review') {
      modes.needs_review += 1;
    }
    const kindKey = m.kind.trim().toLowerCase();
    if (kindKey) {
      kindCounts.set(kindKey, (kindCounts.get(kindKey) ?? 0) + 1);
    }
    for (const c of m.concepts) {
      const ck = c.trim().toLowerCase();
      if (ck) {
        conceptCounts.set(ck, (conceptCounts.get(ck) ?? 0) + 1);
      }
    }
  }

  const kinds: MemoryFacetCount[] = Array.from(kindCounts.entries())
    .map(([id, count]) => ({ id, label: formatMemoryKindLabel(id), count }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));

  const concepts: MemoryFacetCount[] = Array.from(conceptCounts.entries())
    .map(([id, count]) => ({ id, label: `#${id}`, count }))
    .sort((a, b) => b.count - a.count || a.id.localeCompare(b.id));

  return { modes, kinds, concepts };
}

// ---------------------------------------------------------------------------
// Open-Knowledge Markdown + YAML frontmatter serializer & parser
// ---------------------------------------------------------------------------

export interface MemoryDraft {
  slug: string;
  title: string;
  body: string;
  recall: MemoryRecallMode;
  kind: string;
  concepts: string[];
  triggers: string[];
  scope: MemoryScope;
  priority: number;
  confidence: MemoryConfidence;
  links: MemoryLink[];
  meta: Record<string, unknown>;
}

export function createEmptyMemoryDraft(overrides: Partial<MemoryDraft> = {}): MemoryDraft {
  return {
    slug: overrides.slug ?? '',
    title: overrides.title ?? '',
    body: overrides.body ?? '',
    recall: overrides.recall ?? 'ambient',
    kind: overrides.kind ?? 'decision',
    concepts: overrides.concepts ? [...overrides.concepts] : [],
    triggers: overrides.triggers ? [...overrides.triggers] : [],
    scope: {
      agents: overrides.scope?.agents ? [...overrides.scope.agents] : [],
      modes: overrides.scope?.modes ? [...overrides.scope.modes] : [],
    },
    priority: overrides.priority ?? 50,
    confidence: overrides.confidence ?? 'confirmed',
    links: overrides.links ? overrides.links.map((l) => ({ ...l })) : [],
    meta: overrides.meta ? { ...overrides.meta } : {},
  };
}

export function memoryToDraft(memory: ProjectMemory): MemoryDraft {
  return createEmptyMemoryDraft({
    slug: memory.slug,
    title: memory.title,
    body: memory.body,
    recall: memory.recall,
    kind: memory.kind,
    concepts: memory.concepts,
    triggers: memory.triggers,
    scope: memory.scope,
    priority: memory.priority,
    confidence: memory.confidence,
    links: memory.links,
    meta: memory.meta,
  });
}

function quoteYamlScalar(value: string): string {
  if (value === '') return '""';
  const needsQuotes =
    /^[\s\-?:,\[\]{}#&*!|>'"%@`]|[\s]$|[:#]|[\r\n]/.test(value) ||
    /^(true|false|null|yes|no|~|[+-]?\d+(\.\d+)?)$/i.test(value);
  if (!needsQuotes) return value;
  return JSON.stringify(value);
}

function formatInlineYamlList(items: ReadonlyArray<string>): string {
  return `[${items.map((v) => quoteYamlScalar(v)).join(', ')}]`;
}

export function renderMemoryMarkdown(draft: MemoryDraft): string {
  const title = draft.title.trim();
  const slug = draft.slug.trim() || slugifyMemoryText(title) || 'untitled-memory';
  const kind = normalizeMemoryKindInput(draft.kind);
  const priority = Math.max(0, Math.min(100, Math.round(Number.isFinite(draft.priority) ? draft.priority : 50)));
  const concepts = normalizeConceptList(draft.concepts);
  const triggers = normalizeTriggerList(draft.triggers);
  const agents = draft.scope.agents.map((a) => a.trim().replace(/^@+/, '')).filter(Boolean);
  const modes = draft.scope.modes.filter((m): m is SkillMode =>
    (MEMORY_SKILL_MODES as readonly string[]).includes(m),
  );

  const lines: string[] = [
    '---',
    'schema: bridge-memory/v1',
    `slug: ${quoteYamlScalar(slug)}`,
    `title: ${quoteYamlScalar(title)}`,
    `recall: ${draft.recall}`,
    `kind: ${quoteYamlScalar(kind)}`,
    `priority: ${priority}`,
    `confidence: ${draft.confidence}`,
  ];

  if (concepts.length > 0) {
    lines.push(`concepts: ${formatInlineYamlList(concepts)}`);
  }
  if (triggers.length > 0) {
    lines.push(`triggers: ${formatInlineYamlList(triggers)}`);
  }
  if (agents.length > 0 || modes.length > 0) {
    lines.push('scope:');
    if (agents.length > 0) {
      lines.push(`  agents: ${formatInlineYamlList(agents)}`);
    }
    if (modes.length > 0) {
      lines.push(`  modes: ${formatInlineYamlList(modes)}`);
    }
  }
  if (draft.links.length > 0) {
    lines.push('links:');
    for (const link of draft.links) {
      if (!link.target.trim()) continue;
      lines.push(`  - rel: ${link.rel}`);
      lines.push(`    target: ${quoteYamlScalar(link.target.trim())}`);
    }
  }
  const metaKeys = Object.keys(draft.meta ?? {}).sort();
  if (metaKeys.length > 0) {
    lines.push('meta:');
    for (const k of metaKeys) {
      const v = draft.meta[k];
      if (v === undefined) continue;
      const serialized =
        typeof v === 'string' ? quoteYamlScalar(v) : JSON.stringify(v);
      lines.push(`  ${k}: ${serialized}`);
    }
  }
  lines.push('---');

  const body = draft.body.replace(/\r\n/g, '\n').trim();
  return body ? `${lines.join('\n')}\n\n${body}\n` : `${lines.join('\n')}\n`;
}

function unquoteYamlScalar(raw: string): string {
  const s = raw.trim();
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    try {
      const parsed = JSON.parse(s);
      if (typeof parsed === 'string') return parsed;
    } catch {
      return s.slice(1, -1);
    }
  }
  if (s.length >= 2 && s.startsWith("'") && s.endsWith("'")) {
    return s.slice(1, -1).replace(/''/g, "'");
  }
  return s;
}

function parseInlineYamlArray(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed.startsWith('[') || !trimmed.endsWith(']')) return [];
  const inner = trimmed.slice(1, -1).trim();
  if (!inner) return [];
  const out: string[] = [];
  let buf = '';
  let quote: '"' | "'" | null = null;
  let escaped = false;
  for (let i = 0; i < inner.length; i += 1) {
    const ch = inner[i]!;
    if (escaped) {
      buf += ch;
      escaped = false;
      continue;
    }
    if (quote === '"' && ch === '\\') {
      buf += ch;
      escaped = true;
      continue;
    }
    if (quote) {
      buf += ch;
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      buf += ch;
      continue;
    }
    if (ch === ',') {
      const v = unquoteYamlScalar(buf);
      if (v) out.push(v);
      buf = '';
      continue;
    }
    buf += ch;
  }
  const tail = unquoteYamlScalar(buf);
  if (tail) out.push(tail);
  return out;
}

function parseYamlMetaValue(raw: string): unknown {
  const s = raw.trim();
  if (s === '') return '';
  if (s === 'true') return true;
  if (s === 'false') return false;
  if (s === 'null') return null;
  if (/^-?\d+(\.\d+)?$/.test(s)) return Number(s);
  if (
    (s.startsWith('{') && s.endsWith('}')) ||
    (s.startsWith('[') && s.endsWith(']')) ||
    (s.startsWith('"') && s.endsWith('"'))
  ) {
    try {
      return JSON.parse(s);
    } catch {
      return unquoteYamlScalar(s);
    }
  }
  return unquoteYamlScalar(s);
}

export interface ParsedMemoryMarkdown {
  draft: MemoryDraft;
  warnings: string[];
  error: string | null;
}

export function parseMemoryMarkdown(
  raw: string,
  fallback: Partial<MemoryDraft> = {},
): ParsedMemoryMarkdown {
  const normalized = raw.replace(/\r\n/g, '\n');
  const warnings: string[] = [];

  if (!normalized.trimStart().startsWith('---')) {
    const draft = createEmptyMemoryDraft(fallback);
    const trimmed = normalized.trim();
    if (!draft.title && trimmed) {
      const headingMatch = /^#\s+(.+)$/m.exec(trimmed);
      if (headingMatch?.[1]) {
        draft.title = headingMatch[1].trim().slice(0, MEMORY_LIMITS.titleMax);
      }
    }
    draft.body = trimmed;
    if (!draft.slug && draft.title) {
      draft.slug = slugifyMemoryText(draft.title);
    }
    return { draft, warnings, error: null };
  }

  // Frontmatter documents are authoritative: do not resurrect fields deleted in raw YAML.
  const draft = createEmptyMemoryDraft({
    slug: fallback.slug ?? '',
    confidence: fallback.confidence ?? 'confirmed',
  });

  const lines = normalized.split('\n');
  let startIdx = 0;
  while (startIdx < lines.length && lines[startIdx]!.trim() === '') startIdx += 1;
  if (lines[startIdx]?.trim() !== '---') {
    draft.body = normalized.trim();
    return { draft, warnings, error: null };
  }

  let endIdx = -1;
  for (let i = startIdx + 1; i < lines.length; i += 1) {
    if (lines[i]!.trim() === '---') {
      endIdx = i;
      break;
    }
  }
  if (endIdx === -1) {
    return {
      draft,
      warnings,
      error: 'Unclosed YAML frontmatter: missing closing "---" separator.',
    };
  }

  const fmLines = lines.slice(startIdx + 1, endIdx);
  const body = lines.slice(endIdx + 1).join('\n').trim();
  draft.body = body;

  let activeSection: '' | 'concepts' | 'triggers' | 'scope' | 'scope.agents' | 'scope.modes' | 'links' | 'meta' = '';
  let pendingLink: Partial<MemoryLink> | null = null;

  const flushPendingLink = () => {
    if (pendingLink && pendingLink.rel && pendingLink.target) {
      draft.links.push({ rel: pendingLink.rel, target: pendingLink.target });
    }
    pendingLink = null;
  };

  for (const rawLine of fmLines) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    const indent = rawLine.length - rawLine.trimStart().length;

    if (indent === 0) {
      flushPendingLink();
      activeSection = '';
      const colonIdx = rawLine.indexOf(':');
      if (colonIdx === -1) continue;
      const key = rawLine.slice(0, colonIdx).trim().toLowerCase();
      const valRaw = rawLine.slice(colonIdx + 1).trim();

      switch (key) {
        case 'schema':
          break;
        case 'slug':
          draft.slug = slugifyMemoryText(unquoteYamlScalar(valRaw));
          break;
        case 'title':
          draft.title = unquoteYamlScalar(valRaw).slice(0, MEMORY_LIMITS.titleMax);
          break;
        case 'recall': {
          const val = unquoteYamlScalar(valRaw).toLowerCase();
          if (val === 'pinned' || val === 'ambient' || val === 'indexed' || val === 'hidden') {
            draft.recall = val;
          } else {
            warnings.push(`Unknown recall mode "${val}"; kept "${draft.recall}".`);
          }
          break;
        }
        case 'kind':
          draft.kind = normalizeMemoryKindInput(unquoteYamlScalar(valRaw));
          break;
        case 'priority': {
          const n = Number(unquoteYamlScalar(valRaw));
          if (Number.isFinite(n)) {
            draft.priority = Math.max(0, Math.min(100, Math.round(n)));
          }
          break;
        }
        case 'confidence': {
          const val = unquoteYamlScalar(valRaw).toLowerCase();
          if (val === 'confirmed' || val === 'inferred' || val === 'needs_review') {
            draft.confidence = val;
          }
          break;
        }
        case 'concepts':
          if (valRaw.startsWith('[')) {
            draft.concepts = normalizeConceptList(parseInlineYamlArray(valRaw));
          } else {
            draft.concepts = [];
            activeSection = 'concepts';
          }
          break;
        case 'triggers':
          if (valRaw.startsWith('[')) {
            draft.triggers = normalizeTriggerList(parseInlineYamlArray(valRaw));
          } else {
            draft.triggers = [];
            activeSection = 'triggers';
          }
          break;
        case 'scope':
          draft.scope = { agents: [], modes: [] };
          activeSection = 'scope';
          break;
        case 'links':
          draft.links = [];
          activeSection = 'links';
          break;
        case 'meta':
          draft.meta = {};
          activeSection = 'meta';
          break;
        default:
          break;
      }
      continue;
    }

    // Indented lines
    if (activeSection === 'concepts' && trimmed.startsWith('-')) {
      const item = unquoteYamlScalar(trimmed.slice(1));
      if (item) draft.concepts = normalizeConceptList([...draft.concepts, item]);
      continue;
    }
    if (activeSection === 'triggers' && trimmed.startsWith('-')) {
      const item = unquoteYamlScalar(trimmed.slice(1));
      if (item) draft.triggers = normalizeTriggerList([...draft.triggers, item]);
      continue;
    }
    if (activeSection === 'scope' || activeSection === 'scope.agents' || activeSection === 'scope.modes') {
      if (trimmed.startsWith('-')) {
        const item = unquoteYamlScalar(trimmed.slice(1));
        if (activeSection === 'scope.agents' && item) {
          draft.scope.agents.push(item.replace(/^@+/, ''));
        } else if (
          activeSection === 'scope.modes' &&
          (MEMORY_SKILL_MODES as readonly string[]).includes(item)
        ) {
          draft.scope.modes.push(item as SkillMode);
        }
        continue;
      }
      const colonIdx = trimmed.indexOf(':');
      if (colonIdx !== -1) {
        const subKey = trimmed.slice(0, colonIdx).trim().toLowerCase();
        const subVal = trimmed.slice(colonIdx + 1).trim();
        if (subKey === 'agents') {
          if (subVal.startsWith('[')) {
            draft.scope.agents = parseInlineYamlArray(subVal).map((a) => a.replace(/^@+/, ''));
            activeSection = 'scope';
          } else {
            draft.scope.agents = [];
            activeSection = 'scope.agents';
          }
        } else if (subKey === 'modes') {
          if (subVal.startsWith('[')) {
            draft.scope.modes = parseInlineYamlArray(subVal).filter((m): m is SkillMode =>
              (MEMORY_SKILL_MODES as readonly string[]).includes(m),
            );
            activeSection = 'scope';
          } else {
            draft.scope.modes = [];
            activeSection = 'scope.modes';
          }
        }
      }
      continue;
    }
    if (activeSection === 'links') {
      if (trimmed.startsWith('-')) {
        flushPendingLink();
        const rest = trimmed.slice(1).trim();
        if (rest.startsWith('{') && rest.endsWith('}')) {
          const relMatch = /rel\s*:\s*([^,}]+)/i.exec(rest);
          const targetMatch = /target\s*:\s*([^,}]+)/i.exec(rest);
          const rel = relMatch?.[1] ? unquoteYamlScalar(relMatch[1]).toLowerCase() : '';
          const target = targetMatch?.[1] ? unquoteYamlScalar(targetMatch[1]) : '';
          if ((MEMORY_LINK_RELS as readonly string[]).includes(rel) && target) {
            draft.links.push({ rel: rel as MemoryLinkRel, target });
          }
        } else {
          pendingLink = {};
          const colonIdx = rest.indexOf(':');
          if (colonIdx !== -1) {
            const k = rest.slice(0, colonIdx).trim().toLowerCase();
            const v = unquoteYamlScalar(rest.slice(colonIdx + 1));
            if (k === 'rel' && (MEMORY_LINK_RELS as readonly string[]).includes(v.toLowerCase())) {
              pendingLink.rel = v.toLowerCase() as MemoryLinkRel;
            } else if (k === 'target') {
              pendingLink.target = v;
            }
          }
        }
      } else if (pendingLink) {
        const colonIdx = trimmed.indexOf(':');
        if (colonIdx !== -1) {
          const k = trimmed.slice(0, colonIdx).trim().toLowerCase();
          const v = unquoteYamlScalar(trimmed.slice(colonIdx + 1));
          if (k === 'rel' && (MEMORY_LINK_RELS as readonly string[]).includes(v.toLowerCase())) {
            pendingLink.rel = v.toLowerCase() as MemoryLinkRel;
          } else if (k === 'target') {
            pendingLink.target = v;
          }
        }
      }
      continue;
    }
    if (activeSection === 'meta') {
      const colonIdx = trimmed.indexOf(':');
      if (colonIdx !== -1) {
        const mk = trimmed.slice(0, colonIdx).trim();
        const mv = trimmed.slice(colonIdx + 1).trim();
        if (mk) {
          draft.meta[mk] = parseYamlMetaValue(mv);
        }
      }
    }
  }
  flushPendingLink();

  if (!draft.slug && draft.title) {
    draft.slug = slugifyMemoryText(draft.title);
  }

  return { draft, warnings, error: null };
}

export function buildMemoryDraftFromMessage(input: {
  body: string;
  authorId?: string | null;
  channel?: string | null;
  seq?: number | null;
  threadTitle?: string | null;
}): MemoryDraft {
  const cleanBody = (input.body ?? '').trim();
  const nonQuoteLines = cleanBody
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.startsWith('>'));

  const firstLine = (nonQuoteLines[0] ?? input.threadTitle ?? '')
    .replace(/^#+\s*/, '')
    .replace(/\*\*(.+?)\*\*/g, '$1')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\s+/g, ' ')
    .trim();

  const rawTitle = firstLine || input.threadTitle?.trim() || 'Saved note from chat';
  const title =
    rawTitle.length > 80 ? `${rawTitle.slice(0, 79).trimEnd()}…` : rawTitle;

  const meta: Record<string, unknown> = {};
  if (input.channel) meta.source_channel = input.channel;
  if (typeof input.seq === 'number' && input.seq > 0) meta.source_seq = input.seq;
  if (input.authorId) meta.source_author = input.authorId;

  return createEmptyMemoryDraft({
    title,
    slug: slugifyMemoryText(title),
    body: cleanBody,
    recall: 'ambient',
    kind: 'decision',
    confidence: 'confirmed',
    meta,
  });
}

// ---------------------------------------------------------------------------
// Response normalizers (graceful on 404 / older hubs / partial payloads)
// ---------------------------------------------------------------------------

function normalizeMemoryItem(raw: unknown, fallbackProject: string): ProjectMemory | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const id = typeof r.id === 'string' ? r.id.trim() : '';
  const title = typeof r.title === 'string' ? r.title.trim() : '';
  if (!id || !title) return null;

  const recallRaw = typeof r.recall === 'string' ? r.recall.toLowerCase() : 'ambient';
  const recall: MemoryRecallMode =
    recallRaw === 'pinned' ||
    recallRaw === 'ambient' ||
    recallRaw === 'indexed' ||
    recallRaw === 'hidden'
      ? recallRaw
      : 'ambient';

  const sourceRaw = typeof r.source === 'string' ? r.source.toLowerCase() : 'human';
  const source: MemorySource =
    sourceRaw === 'human' ||
    sourceRaw === 'agent' ||
    sourceRaw === 'repo' ||
    sourceRaw === 'import'
      ? sourceRaw
      : 'human';

  const confRaw = typeof r.confidence === 'string' ? r.confidence.toLowerCase() : 'confirmed';
  const confidence: MemoryConfidence =
    confRaw === 'confirmed' || confRaw === 'inferred' || confRaw === 'needs_review'
      ? confRaw
      : 'confirmed';

  const scopeRaw = r.scope && typeof r.scope === 'object' ? (r.scope as Record<string, unknown>) : {};
  const agents = Array.isArray(scopeRaw.agents)
    ? scopeRaw.agents.filter((a): a is string => typeof a === 'string' && a.trim().length > 0)
    : [];
  const modes = Array.isArray(scopeRaw.modes)
    ? scopeRaw.modes.filter(
        (m): m is SkillMode =>
          typeof m === 'string' && (MEMORY_SKILL_MODES as readonly string[]).includes(m),
      )
    : [];

  const links: MemoryLink[] = Array.isArray(r.links)
    ? r.links
        .filter((l): l is Record<string, unknown> => Boolean(l && typeof l === 'object'))
        .map((l) => {
          const rel = typeof l.rel === 'string' ? l.rel.toLowerCase() : '';
          const target = typeof l.target === 'string' ? l.target.trim() : '';
          if ((MEMORY_LINK_RELS as readonly string[]).includes(rel) && target) {
            return { rel: rel as MemoryLinkRel, target };
          }
          return null;
        })
        .filter((l): l is MemoryLink => l !== null)
    : [];

  return {
    id,
    project_slug:
      typeof r.project_slug === 'string' && r.project_slug.trim()
        ? r.project_slug.trim()
        : fallbackProject,
    slug:
      typeof r.slug === 'string' && r.slug.trim()
        ? r.slug.trim()
        : slugifyMemoryText(title),
    title,
    body: typeof r.body === 'string' ? r.body : '',
    recall,
    kind: typeof r.kind === 'string' && r.kind.trim() ? r.kind.trim() : 'decision',
    concepts: Array.isArray(r.concepts)
      ? r.concepts.filter((c): c is string => typeof c === 'string' && c.trim().length > 0)
      : [],
    triggers: Array.isArray(r.triggers)
      ? r.triggers.filter((t): t is string => typeof t === 'string' && t.trim().length > 0)
      : [],
    scope: { agents, modes },
    priority:
      typeof r.priority === 'number' && Number.isFinite(r.priority)
        ? Math.max(0, Math.min(100, Math.round(r.priority)))
        : 50,
    source,
    repo_path: typeof r.repo_path === 'string' && r.repo_path.trim() ? r.repo_path.trim() : null,
    author_id: typeof r.author_id === 'string' ? r.author_id : '',
    confidence,
    links,
    meta:
      r.meta && typeof r.meta === 'object' && !Array.isArray(r.meta)
        ? (r.meta as Record<string, unknown>)
        : {},
    content_hash: typeof r.content_hash === 'string' ? r.content_hash : '',
    recall_count:
      typeof r.recall_count === 'number' && Number.isFinite(r.recall_count)
        ? Math.max(0, Math.floor(r.recall_count))
        : 0,
    last_recalled_at:
      typeof r.last_recalled_at === 'string' && r.last_recalled_at.trim()
        ? r.last_recalled_at
        : null,
    embedded: Boolean(r.embedded),
    created_at: typeof r.created_at === 'string' ? r.created_at : '',
    updated_at: typeof r.updated_at === 'string' ? r.updated_at : '',
  };
}

export function normalizeProjectMemoriesResponse(
  raw: unknown,
  projectSlug: string,
): ProjectMemoriesResponse {
  const obj = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const memories = Array.isArray(obj.memories)
    ? obj.memories
        .map((item) => normalizeMemoryItem(item, projectSlug))
        .filter((m): m is ProjectMemory => m !== null)
    : [];

  const settingsRaw =
    obj.settings && typeof obj.settings === 'object'
      ? (obj.settings as Record<string, unknown>)
      : {};
  const settings: ProjectMemorySettings = {
    project_slug:
      typeof settingsRaw.project_slug === 'string' && settingsRaw.project_slug
        ? settingsRaw.project_slug
        : projectSlug,
    pinned_char_budget:
      typeof settingsRaw.pinned_char_budget === 'number' && Number.isFinite(settingsRaw.pinned_char_budget)
        ? settingsRaw.pinned_char_budget
        : DEFAULT_MEMORY_SETTINGS.pinned_char_budget,
    ambient_char_budget:
      typeof settingsRaw.ambient_char_budget === 'number' && Number.isFinite(settingsRaw.ambient_char_budget)
        ? settingsRaw.ambient_char_budget
        : DEFAULT_MEMORY_SETTINGS.ambient_char_budget,
    ambient_top_k:
      typeof settingsRaw.ambient_top_k === 'number' && Number.isFinite(settingsRaw.ambient_top_k)
        ? settingsRaw.ambient_top_k
        : DEFAULT_MEMORY_SETTINGS.ambient_top_k,
    min_similarity_bps:
      typeof settingsRaw.min_similarity_bps === 'number' && Number.isFinite(settingsRaw.min_similarity_bps)
        ? settingsRaw.min_similarity_bps
        : DEFAULT_MEMORY_SETTINGS.min_similarity_bps,
    require_pin_approval:
      typeof settingsRaw.require_pin_approval === 'boolean'
        ? settingsRaw.require_pin_approval
        : DEFAULT_MEMORY_SETTINGS.require_pin_approval,
    mirror_to_disk:
      typeof settingsRaw.mirror_to_disk === 'boolean'
        ? settingsRaw.mirror_to_disk
        : DEFAULT_MEMORY_SETTINGS.mirror_to_disk,
    auto_capture_policy: normalizeAutoCapturePolicy(settingsRaw.auto_capture_policy),
    auto_capture_max_per_turn: normalizeAutoCaptureMaxPerTurn(
      settingsRaw.auto_capture_max_per_turn,
    ),
    embedding_provider:
      typeof settingsRaw.embedding_provider === 'string' ? settingsRaw.embedding_provider : null,
    embedding_model:
      typeof settingsRaw.embedding_model === 'string' ? settingsRaw.embedding_model : null,
    updated_at: typeof settingsRaw.updated_at === 'string' ? settingsRaw.updated_at : '',
  };

  const derivedCounts: ProjectMemoriesCounts = {
    pinned: memories.filter((m) => m.recall === 'pinned').length,
    ambient: memories.filter((m) => m.recall === 'ambient').length,
    indexed: memories.filter((m) => m.recall === 'indexed').length,
    hidden: memories.filter((m) => m.recall === 'hidden').length,
    needs_review: memories.filter((m) => m.confidence === 'needs_review').length,
  };
  const countsRaw =
    obj.counts && typeof obj.counts === 'object' ? (obj.counts as Record<string, unknown>) : null;
  const counts: ProjectMemoriesCounts = {
    pinned: typeof countsRaw?.pinned === 'number' ? countsRaw.pinned : derivedCounts.pinned,
    ambient: typeof countsRaw?.ambient === 'number' ? countsRaw.ambient : derivedCounts.ambient,
    indexed: typeof countsRaw?.indexed === 'number' ? countsRaw.indexed : derivedCounts.indexed,
    hidden: typeof countsRaw?.hidden === 'number' ? countsRaw.hidden : derivedCounts.hidden,
    needs_review:
      typeof countsRaw?.needs_review === 'number'
        ? countsRaw.needs_review
        : derivedCounts.needs_review,
  };

  const derivedPinnedChars = memories
    .filter((m) => m.recall === 'pinned')
    .reduce((acc, m) => acc + m.title.length + m.body.length, 0);

  const embRaw =
    obj.embedding_status && typeof obj.embedding_status === 'object'
      ? (obj.embedding_status as Record<string, unknown>)
      : {};
  const embedding_status: MemoryEmbeddingStatus = {
    provider: typeof embRaw.provider === 'string' ? embRaw.provider : 'none',
    model: typeof embRaw.model === 'string' ? embRaw.model : null,
    available: Boolean(embRaw.available),
    embedded_count:
      typeof embRaw.embedded_count === 'number' && Number.isFinite(embRaw.embedded_count)
        ? embRaw.embedded_count
        : 0,
    total_embeddable:
      typeof embRaw.total_embeddable === 'number' && Number.isFinite(embRaw.total_embeddable)
        ? embRaw.total_embeddable
        : 0,
    mode: typeof embRaw.mode === 'string' ? embRaw.mode : 'lexical_fallback',
  };

  const pinnedCharsUsed =
    typeof obj.pinned_chars_used === 'number' && Number.isFinite(obj.pinned_chars_used)
      ? obj.pinned_chars_used
      : derivedPinnedChars;
  const pinnedTokenCount =
    typeof obj.pinned_token_count === 'number' &&
    Number.isFinite(obj.pinned_token_count) &&
    obj.pinned_token_count >= 0
      ? Math.round(obj.pinned_token_count)
      : estimateMemoryTokens(pinnedCharsUsed);
  const pinnedTokenBudget =
    typeof obj.pinned_token_budget === 'number' &&
    Number.isFinite(obj.pinned_token_budget) &&
    obj.pinned_token_budget > 0
      ? Math.round(obj.pinned_token_budget)
      : estimateMemoryTokens(settings.pinned_char_budget);
  const pinnedBudgetOverflow =
    typeof obj.pinned_budget_overflow === 'boolean'
      ? obj.pinned_budget_overflow
      : pinnedCharsUsed > settings.pinned_char_budget;

  return {
    project_slug:
      typeof obj.project_slug === 'string' && obj.project_slug ? obj.project_slug : projectSlug,
    settings,
    counts,
    pinned_chars_used: pinnedCharsUsed,
    pinned_token_count: pinnedTokenCount,
    pinned_token_budget: pinnedTokenBudget,
    pinned_budget_overflow: pinnedBudgetOverflow,
    embedding_status,
    repo_ref: typeof obj.repo_ref === 'string' ? obj.repo_ref : null,
    repo_commit_sha: typeof obj.repo_commit_sha === 'string' ? obj.repo_commit_sha : null,
    repo_error: typeof obj.repo_error === 'string' ? obj.repo_error : null,
    warnings: Array.isArray(obj.warnings)
      ? obj.warnings.filter((w): w is string => typeof w === 'string' && w.trim().length > 0)
      : [],
    memories,
  };
}

export function normalizeMemoryRecallResponse(
  raw: unknown,
  projectSlug: string,
): MemoryRecallResponse {
  const obj = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const pinned = Array.isArray(obj.pinned)
    ? obj.pinned
        .map((item) => normalizeMemoryItem(item, projectSlug))
        .filter((m): m is ProjectMemory => m !== null)
    : [];

  const ambient: MemoryRecallHit[] = Array.isArray(obj.ambient)
    ? obj.ambient
        .map((hit): MemoryRecallHit | null => {
          if (!hit || typeof hit !== 'object') return null;
          const h = hit as Record<string, unknown>;
          const memory = normalizeMemoryItem(h.memory, projectSlug);
          if (!memory) return null;
          return {
            memory,
            score: typeof h.score === 'number' && Number.isFinite(h.score) ? h.score : 0,
            vector_score:
              typeof h.vector_score === 'number' && Number.isFinite(h.vector_score)
                ? h.vector_score
                : null,
            lexical_score:
              typeof h.lexical_score === 'number' && Number.isFinite(h.lexical_score)
                ? h.lexical_score
                : null,
            trigger_boost:
              typeof h.trigger_boost === 'number' && Number.isFinite(h.trigger_boost)
                ? h.trigger_boost
                : 0,
            reason: typeof h.reason === 'string' ? h.reason : '',
          };
        })
        .filter((h): h is MemoryRecallHit => h !== null)
    : [];

  const pinnedChars =
    typeof obj.pinned_chars === 'number' && Number.isFinite(obj.pinned_chars) ? obj.pinned_chars : 0;
  const pinnedBudget =
    typeof obj.pinned_budget === 'number' && Number.isFinite(obj.pinned_budget)
      ? obj.pinned_budget
      : DEFAULT_MEMORY_SETTINGS.pinned_char_budget;
  const pinnedTokenCount =
    typeof obj.pinned_token_count === 'number' &&
    Number.isFinite(obj.pinned_token_count) &&
    obj.pinned_token_count >= 0
      ? Math.round(obj.pinned_token_count)
      : estimateMemoryTokens(pinnedChars);
  const pinnedTokenBudget =
    typeof obj.pinned_token_budget === 'number' &&
    Number.isFinite(obj.pinned_token_budget) &&
    obj.pinned_token_budget > 0
      ? Math.round(obj.pinned_token_budget)
      : estimateMemoryTokens(pinnedBudget);

  return {
    project_slug:
      typeof obj.project_slug === 'string' && obj.project_slug ? obj.project_slug : projectSlug,
    pinned,
    pinned_chars: pinnedChars,
    pinned_budget: pinnedBudget,
    pinned_token_count: pinnedTokenCount,
    pinned_token_budget: pinnedTokenBudget,
    pinned_dropped: typeof obj.pinned_dropped === 'number' ? obj.pinned_dropped : 0,
    pinned_revision: typeof obj.pinned_revision === 'string' ? obj.pinned_revision : '',
    ambient,
    ambient_chars: typeof obj.ambient_chars === 'number' ? obj.ambient_chars : 0,
    ambient_budget:
      typeof obj.ambient_budget === 'number'
        ? obj.ambient_budget
        : DEFAULT_MEMORY_SETTINGS.ambient_char_budget,
    indexed_concepts: Array.isArray(obj.indexed_concepts)
      ? obj.indexed_concepts.filter((c): c is string => typeof c === 'string')
      : [],
    indexed_count: typeof obj.indexed_count === 'number' ? obj.indexed_count : 0,
    retrieval_mode: typeof obj.retrieval_mode === 'string' ? obj.retrieval_mode : 'lexical_fallback',
    embedding_provider: typeof obj.embedding_provider === 'string' ? obj.embedding_provider : 'none',
    embedding_model: typeof obj.embedding_model === 'string' ? obj.embedding_model : null,
    prompt_section: typeof obj.prompt_section === 'string' ? obj.prompt_section : '',
  };
}

export function normalizeRunMemoriesResponse(raw: unknown): MemoryRecallLogEntry[] {
  const list = Array.isArray(raw)
    ? raw
    : raw && typeof raw === 'object' && Array.isArray((raw as Record<string, unknown>).memories)
      ? ((raw as Record<string, unknown>).memories as unknown[])
      : [];

  const out: MemoryRecallLogEntry[] = [];
  for (const entry of list) {
    if (!entry || typeof entry !== 'object') continue;
    const e = entry as Record<string, unknown>;
    const memoryId = typeof e.memory_id === 'string' ? e.memory_id.trim() : '';
    const memoryTitle = typeof e.memory_title === 'string' ? e.memory_title.trim() : '';
    if (!memoryId && !memoryTitle) continue;
    const modeRaw = typeof e.recall_mode === 'string' ? e.recall_mode.toLowerCase() : 'ambient';
    const recall_mode: MemoryRecallMode =
      modeRaw === 'pinned' || modeRaw === 'ambient' || modeRaw === 'indexed' || modeRaw === 'hidden'
        ? modeRaw
        : 'ambient';
    out.push({
      id: typeof e.id === 'number' ? e.id : out.length + 1,
      project_slug: typeof e.project_slug === 'string' ? e.project_slug : '',
      memory_id: memoryId,
      memory_title: memoryTitle || (typeof e.memory_slug === 'string' ? e.memory_slug : memoryId),
      memory_slug: typeof e.memory_slug === 'string' ? e.memory_slug : '',
      run_id: typeof e.run_id === 'string' ? e.run_id : null,
      agent_id: typeof e.agent_id === 'string' ? e.agent_id : '',
      recall_mode,
      score: typeof e.score === 'number' && Number.isFinite(e.score) ? e.score : null,
      reason: typeof e.reason === 'string' ? e.reason : '',
      created_at: typeof e.created_at === 'string' ? e.created_at : '',
    });
  }
  return out;
}

export function normalizeExportFiles(raw: unknown): MemoryExportFile[] {
  if (typeof raw === 'string' && raw.trim()) {
    return [{ path: 'memories.md', filename: 'memories.md', content: raw }];
  }
  if (Array.isArray(raw)) {
    return raw
      .filter((f): f is Record<string, unknown> => Boolean(f && typeof f === 'object'))
      .map((f, idx) => {
        const path =
          typeof f.path === 'string' && f.path.trim()
            ? f.path.trim()
            : typeof f.filename === 'string' && f.filename.trim()
              ? f.filename.trim()
              : typeof f.slug === 'string' && f.slug.trim()
                ? `${f.slug.trim()}.md`
                : `memory-${idx + 1}.md`;
        const content =
          typeof f.content === 'string'
            ? f.content
            : typeof f.markdown === 'string'
              ? f.markdown
              : '';
        return {
          path,
          filename: path,
          slug: typeof f.slug === 'string' ? f.slug : undefined,
          content,
        };
      })
      .filter((f) => Boolean(f.content));
  }
  if (raw && typeof raw === 'object' && Array.isArray((raw as Record<string, unknown>).files)) {
    return normalizeExportFiles((raw as Record<string, unknown>).files);
  }
  return [];
}

export function isUnsupportedMemoriesError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const status = (err as { status?: unknown }).status;
  return status === 404 || status === 405 || status === 501;
}

export interface StagedBudgetDecisionInfo {
  staged: true;
  approvalId: string | null;
  memory: ProjectMemory | null;
  message: string;
}

const DEFAULT_STAGED_BUDGET_MESSAGE =
  'Pinned token budget exceeded — this memory was staged in Needs Review and a Needs You Decision Card was raised.';

export function extractStagedBudgetDecision(input: unknown): StagedBudgetDecisionInfo | null {
  if (!input || typeof input !== 'object') return null;
  const obj = input as Record<string, unknown>;

  if (typeof obj.status === 'number') {
    const body =
      obj.body && typeof obj.body === 'object' ? (obj.body as Record<string, unknown>) : null;
    const bodyStatus = typeof body?.status === 'string' ? body.status.toLowerCase() : '';
    const isStagedBody = bodyStatus === 'staged_for_budget_decision';
    const isBudget409 =
      obj.status === 409 &&
      (isStagedBody ||
        typeof body?.approval_id === 'string' ||
        (typeof obj.message === 'string' && /pinned.*budget|staged|decision/i.test(obj.message)) ||
        (typeof body?.error === 'string' && /pinned.*budget|staged|decision/i.test(body.error)));
    if (!isStagedBody && !isBudget409) return null;

    const rawMem =
      body?.memory && typeof body.memory === 'object' ? normalizeMemoryItem(body.memory, '') : null;
    const approvalId =
      typeof body?.approval_id === 'string' && body.approval_id.trim()
        ? body.approval_id.trim()
        : typeof rawMem?.meta?.pinned_budget_approval_id === 'string' &&
            rawMem.meta.pinned_budget_approval_id.trim()
          ? rawMem.meta.pinned_budget_approval_id.trim()
          : null;
    const serverMsg =
      (typeof body?.message === 'string' && body.message.trim()) ||
      (typeof body?.note === 'string' && body.note.trim()) ||
      (typeof body?.error === 'string' && body.error.trim()) ||
      (typeof obj.message === 'string' && obj.message.trim()) ||
      '';
    return {
      staged: true,
      approvalId,
      memory: rawMem,
      message: serverMsg || DEFAULT_STAGED_BUDGET_MESSAGE,
    };
  }

  if (typeof obj.status === 'string' && obj.status.toLowerCase() === 'staged_for_budget_decision') {
    const rawMem =
      obj.memory && typeof obj.memory === 'object' ? normalizeMemoryItem(obj.memory, '') : null;
    const approvalId =
      typeof obj.approval_id === 'string' && obj.approval_id.trim()
        ? obj.approval_id.trim()
        : typeof rawMem?.meta?.pinned_budget_approval_id === 'string' &&
            rawMem.meta.pinned_budget_approval_id.trim()
          ? rawMem.meta.pinned_budget_approval_id.trim()
          : null;
    const serverMsg =
      (typeof obj.message === 'string' && obj.message.trim()) ||
      (typeof obj.note === 'string' && obj.note.trim()) ||
      '';
    return {
      staged: true,
      approvalId,
      memory: rawMem,
      message: serverMsg || DEFAULT_STAGED_BUDGET_MESSAGE,
    };
  }

  const meta =
    obj.meta && typeof obj.meta === 'object' ? (obj.meta as Record<string, unknown>) : null;
  if (obj.confidence === 'needs_review' && meta?.pinned_budget_blocked === true) {
    const rawMem = normalizeMemoryItem(obj, '');
    const approvalId =
      typeof meta.pinned_budget_approval_id === 'string' && meta.pinned_budget_approval_id.trim()
        ? meta.pinned_budget_approval_id.trim()
        : null;
    return {
      staged: true,
      approvalId,
      memory: rawMem,
      message: DEFAULT_STAGED_BUDGET_MESSAGE,
    };
  }

  return null;
}

export function summarizeRunMemories(entries: ReadonlyArray<MemoryRecallLogEntry>): {
  pinned: MemoryRecallLogEntry[];
  ambient: MemoryRecallLogEntry[];
  other: MemoryRecallLogEntry[];
  total: number;
} {
  const seen = new Set<string>();
  const pinned: MemoryRecallLogEntry[] = [];
  const ambient: MemoryRecallLogEntry[] = [];
  const other: MemoryRecallLogEntry[] = [];
  for (const entry of entries) {
    const key = `${entry.recall_mode}:${entry.memory_id || entry.memory_slug || entry.memory_title}`;
    if (seen.has(key)) continue;
    seen.add(key);
    if (entry.recall_mode === 'pinned') pinned.push(entry);
    else if (entry.recall_mode === 'ambient') ambient.push(entry);
    else other.push(entry);
  }
  return {
    pinned,
    ambient,
    other,
    total: pinned.length + ambient.length + other.length,
  };
}
