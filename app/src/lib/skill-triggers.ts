/**
 * Pure helpers for `SKILL.md` v2 skills (Context M4): v1 -> v2 normalization, source and
 * activation metadata, trigger summaries, trigger-list parsing, the client-side
 * `bridge-skill/v2` Markdown + YAML previewer, editor draft validation, the Live Skill
 * Trigger Tester request/response shaping, and RBAC gates.
 *
 * No React / React Native imports so the module runs directly under `node --test`.
 */
import type {
  CallerInfo,
  CreateProjectSkillInput,
  ProjectSkill,
  SkillActivationConfig,
  SkillActivationMode,
  SkillEvalCase,
  SkillEvals,
  SkillMode,
  SkillSource,
  SkillTriggerMatch,
  SkillTriggers,
  SkillTriggerTestInput,
  SkillTriggerTestResponse,
} from '../types/bridge';

export type SkillBadgeTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger' | 'muted';

export type SkillIconName =
  | 'broadcast'
  | 'shield'
  | 'code-branch'
  | 'layers'
  | 'check-circle'
  | 'now'
  | 'pause'
  | 'file'
  | 'hash'
  | 'alert'
  | 'sparkles';

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

export const SKILL_SCHEMA_V2 = 'bridge-skill/v2';

export const SKILL_SOURCES: readonly SkillSource[] = ['hub_global', 'admin', 'repo', 'external_registry'];

export const SKILL_ACTIVATION_MODES: readonly SkillActivationMode[] = [
  'always',
  'triggered',
  'manual',
];

export const SKILL_TURN_MODES: readonly SkillMode[] = ['build', 'review', 'plan', 'health_check'];

export const DEFAULT_SKILL_MIN_SIMILARITY_BPS = 6200;
export const MIN_SKILL_SIMILARITY_BPS = 2500;
export const MAX_SKILL_SIMILARITY_BPS = 9500;
export const DEFAULT_SKILL_PRIORITY = 50;
export const MIN_SKILL_PRIORITY = 0;
export const MAX_SKILL_PRIORITY = 100;
export const DEFAULT_MAX_TRIGGERED_SKILLS = 3;

export const DEFAULT_SKILL_ACTIVATION: Readonly<SkillActivationConfig> = Object.freeze({
  mode: 'always',
  min_similarity_bps: DEFAULT_SKILL_MIN_SIMILARITY_BPS,
  priority: DEFAULT_SKILL_PRIORITY,
  max_inject_chars: null,
});

export const SKILL_LIMITS = Object.freeze({
  nameChars: 80,
  descriptionChars: 240,
  bodyChars: 8_000,
  triggersPerKind: 24,
  paths: 24,
  keywords: 24,
  errorPatterns: 24,
  semanticPhrases: 16,
  triggerChars: 200,
  skillsPerProject: 40,
});

export type SkillTriggerKind = 'paths' | 'keywords' | 'error_patterns' | 'semantic_phrases';

export const SKILL_TRIGGER_KINDS: readonly SkillTriggerKind[] = [
  'paths',
  'keywords',
  'error_patterns',
  'semantic_phrases',
];

export const SKILL_TRIGGER_KIND_LIMITS: Readonly<Record<SkillTriggerKind, number>> = Object.freeze({
  paths: SKILL_LIMITS.paths,
  keywords: SKILL_LIMITS.keywords,
  error_patterns: SKILL_LIMITS.errorPatterns,
  semantic_phrases: SKILL_LIMITS.semanticPhrases,
});

// ---------------------------------------------------------------------------
// Normalization (v1 -> v2, fully backwards compatible)
// ---------------------------------------------------------------------------

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function clampInt(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, Math.round(value)));
}

export function isSkillSource(value: unknown): value is SkillSource {
  return value === 'repo' || value === 'admin' || value === 'hub_global' || value === 'external_registry';
}

export function isSkillActivationMode(value: unknown): value is SkillActivationMode {
  return value === 'always' || value === 'triggered' || value === 'manual';
}

export function isSkillTurnMode(value: unknown): value is SkillMode {
  return value === 'build' || value === 'review' || value === 'plan' || value === 'health_check';
}

/** Trims, drops empties/non-strings, and de-duplicates (first spelling wins) a string list. */
export function normalizeStringList(value: unknown, opts?: { caseInsensitive?: boolean }): string[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== 'string') continue;
    const trimmed = item.trim();
    if (!trimmed) continue;
    const key = opts?.caseInsensitive ? trimmed.toLowerCase() : trimmed;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(trimmed);
  }
  return out;
}

/** Missing or partial activation (v1 skills) defaults to `always` / 0.62 / priority 50. */
export function normalizeSkillActivation(raw: unknown): SkillActivationConfig {
  if (!isRecord(raw)) return { ...DEFAULT_SKILL_ACTIVATION };
  const mode = isSkillActivationMode(raw.mode) ? raw.mode : DEFAULT_SKILL_ACTIVATION.mode;
  const bps = finiteNumber(raw.min_similarity_bps);
  const priority = finiteNumber(raw.priority);
  const maxInject = finiteNumber(raw.max_inject_chars);
  return {
    mode,
    min_similarity_bps:
      bps === null
        ? DEFAULT_SKILL_MIN_SIMILARITY_BPS
        : clampInt(bps, MIN_SKILL_SIMILARITY_BPS, MAX_SKILL_SIMILARITY_BPS),
    priority:
      priority === null
        ? DEFAULT_SKILL_PRIORITY
        : clampInt(priority, MIN_SKILL_PRIORITY, MAX_SKILL_PRIORITY),
    max_inject_chars: maxInject !== null && maxInject > 0 ? Math.round(maxInject) : null,
  };
}

export function emptySkillTriggers(): SkillTriggers {
  return { paths: [], keywords: [], error_patterns: [], semantic_phrases: [] };
}

/** Missing triggers (v1 skills) default to four empty lists. */
export function normalizeSkillTriggers(raw: unknown): SkillTriggers {
  if (!isRecord(raw)) return emptySkillTriggers();
  return {
    paths: normalizeStringList(raw.paths),
    keywords: normalizeStringList(raw.keywords, { caseInsensitive: true }),
    error_patterns: normalizeStringList(raw.error_patterns),
    semantic_phrases: normalizeStringList(raw.semantic_phrases, { caseInsensitive: true }),
  };
}

function normalizeEvalCase(raw: unknown): SkillEvalCase | null {
  if (!isRecord(raw) || typeof raw.query !== 'string' || !raw.query.trim()) return null;
  const out: SkillEvalCase = { query: raw.query.trim() };
  const touched = normalizeStringList(raw.touched_paths);
  if (touched.length > 0) out.touched_paths = touched;
  if (isSkillTurnMode(raw.mode)) out.mode = raw.mode;
  return out;
}

export function normalizeSkillEvals(raw: unknown): SkillEvals {
  if (!isRecord(raw)) return { should_fire: [], must_not_fire: [] };
  const pick = (list: unknown) =>
    Array.isArray(list)
      ? list.map(normalizeEvalCase).filter((c): c is SkillEvalCase => c !== null)
      : [];
  return { should_fire: pick(raw.should_fire), must_not_fire: pick(raw.must_not_fire) };
}

/** Normalizes one skill from any server version so every v2 field is present. */
export function normalizeProjectSkill(raw: ProjectSkill): ProjectSkill {
  const modes = Array.isArray(raw.modes) ? raw.modes.filter(isSkillTurnMode) : [];
  return {
    ...raw,
    name: typeof raw.name === 'string' ? raw.name : '',
    description: typeof raw.description === 'string' ? raw.description : '',
    body: typeof raw.body === 'string' ? raw.body : '',
    modes,
    enabled: raw.enabled !== false,
    source: isSkillSource(raw.source) ? raw.source : 'admin',
    activation: normalizeSkillActivation(raw.activation),
    triggers: normalizeSkillTriggers(raw.triggers),
    evals: normalizeSkillEvals(raw.evals),
    overridden_disabled: raw.overridden_disabled === true,
  };
}

export function normalizeProjectSkills(raw: ReadonlyArray<ProjectSkill> | null | undefined): ProjectSkill[] {
  return Array.isArray(raw) ? raw.map(normalizeProjectSkill) : [];
}

/** True when a skill can reach a prompt in this project (enabled and not opted out here). */
export function isSkillEffectivelyEnabled(skill: Pick<ProjectSkill, 'enabled' | 'overridden_disabled'>): boolean {
  return skill.enabled && skill.overridden_disabled !== true;
}

export interface SkillDisabledState {
  /** True when the skill's canonical stored `enabled` flag is false (hub-wide or project/repo). */
  canonicalDisabled: boolean;
  /** Label for the canonical disabled badge, or null when canonically enabled. */
  canonicalDisabledLabel: string | null;
  /** True when canonically enabled, but opted out for this project via override. */
  projectOverriddenDisabled: boolean;
  /** Value of the "This project" switch (off when disabled hub-wide OR opted out for this project). */
  projectSwitchValue: boolean;
  /** Disabled state of the "This project" switch (disabled when the canonical skill is off). */
  projectSwitchDisabled: boolean;
}

/**
 * Computes consistent card badge and per-project override switch states without conflating
 * a Hub-global skill's canonical `enabled` flag with a project's local `overridden_disabled`.
 */
export function describeSkillDisabledState(
  skill: Pick<ProjectSkill, 'source' | 'enabled' | 'overridden_disabled'>,
): SkillDisabledState {
  const canonicalDisabled = !skill.enabled;
  const projectOverriddenDisabled = skill.enabled && skill.overridden_disabled === true;
  return {
    canonicalDisabled,
    canonicalDisabledLabel: canonicalDisabled
      ? skill.source === 'hub_global'
        ? 'Disabled hub-wide'
        : 'Disabled'
      : null,
    projectOverriddenDisabled,
    projectSwitchValue: skill.enabled && skill.overridden_disabled !== true,
    projectSwitchDisabled: canonicalDisabled,
  };
}

// ---------------------------------------------------------------------------
// Source / activation metadata
// ---------------------------------------------------------------------------

export interface SkillBadgeMeta {
  label: string;
  tone: SkillBadgeTone;
  icon: SkillIconName;
  glyph: string;
  description: string;
}

export function formatSkillSourceMeta(source: SkillSource): SkillBadgeMeta {
  switch (source) {
    case 'hub_global':
      return {
        label: 'Hub Global',
        tone: 'success',
        icon: 'broadcast',
        glyph: '◎',
        description: 'Hub-wide default skill shared by every project unless disabled here.',
      };
    case 'admin':
      return {
        label: 'Project',
        tone: 'accent',
        icon: 'shield',
        glyph: '◆',
        description: 'Admin skill scoped to this project; overrides repo and Hub skills with the same name.',
      };
    case 'repo':
      return {
        label: 'Repo',
        tone: 'neutral',
        icon: 'code-branch',
        glyph: '⎇',
        description: 'Loaded read-only from .bridge/skills/ on the default branch.',
      };
    case 'external_registry':
      return {
        label: 'Registry',
        tone: 'neutral',
        icon: 'layers',
        glyph: '⧉',
        description: 'Synced read-only from a pinned external skill registry commit.',
      };
  }
}

export function formatSkillActivationMeta(mode: SkillActivationMode): SkillBadgeMeta {
  switch (mode) {
    case 'always':
      return {
        label: 'Always',
        tone: 'neutral',
        icon: 'check-circle',
        glyph: '●',
        description: 'Injected on every turn whose mode matches (v1 behavior).',
      };
    case 'triggered':
      return {
        label: 'Triggered',
        tone: 'warning',
        icon: 'now',
        glyph: '⚡',
        description: 'Fires only when a path, keyword, error pattern, or semantic match clears the bar.',
      };
    case 'manual':
      return {
        label: 'Manual',
        tone: 'muted',
        icon: 'pause',
        glyph: '○',
        description: 'Never auto-injected; available only when explicitly requested.',
      };
  }
}

export function formatSkillTurnModeLabel(mode: SkillMode): string {
  switch (mode) {
    case 'build':
      return 'Build';
    case 'review':
      return 'Review';
    case 'plan':
      return 'Plan';
    case 'health_check':
      return 'Health check';
  }
}

// ---------------------------------------------------------------------------
// Similarity / priority conversions
// ---------------------------------------------------------------------------

export function bpsToSimilarity(bps: number): number {
  return Math.round(bps) / 10_000;
}

export function similarityToBps(similarity: number): number {
  return clampInt(similarity * 10_000, MIN_SKILL_SIMILARITY_BPS, MAX_SKILL_SIMILARITY_BPS);
}

/** `6200` -> `"0.62"`, `6250` -> `"0.625"`. */
export function formatSimilarity(bps: number): string {
  return String(Number(bpsToSimilarity(bps).toFixed(4)));
}

export type ParseResult<T> = { ok: true; value: T } | { ok: false; error: string };

/** Accepts `0.62`, `.62`, or `62%`; the result must sit within 0.25–0.95. */
export function parseSimilarityInput(text: string): ParseResult<number> {
  const trimmed = text.trim();
  if (!trimmed) return { ok: true, value: DEFAULT_SKILL_MIN_SIMILARITY_BPS };
  const percent = trimmed.endsWith('%');
  const numeric = Number(percent ? trimmed.slice(0, -1).trim() : trimmed);
  if (!Number.isFinite(numeric)) {
    return { ok: false, error: 'Min similarity must be a number between 0.25 and 0.95.' };
  }
  const value = percent ? numeric / 100 : numeric;
  const bps = Math.round(value * 10_000);
  if (bps < MIN_SKILL_SIMILARITY_BPS || bps > MAX_SKILL_SIMILARITY_BPS) {
    return { ok: false, error: 'Min similarity must be between 0.25 and 0.95.' };
  }
  return { ok: true, value: bps };
}

export function parsePriorityInput(text: string): ParseResult<number> {
  const trimmed = text.trim();
  if (!trimmed) return { ok: true, value: DEFAULT_SKILL_PRIORITY };
  if (!/^\d+$/.test(trimmed)) {
    return { ok: false, error: 'Priority must be a whole number between 0 and 100.' };
  }
  const value = Number(trimmed);
  if (value < MIN_SKILL_PRIORITY || value > MAX_SKILL_PRIORITY) {
    return { ok: false, error: 'Priority must be between 0 and 100.' };
  }
  return { ok: true, value };
}

// ---------------------------------------------------------------------------
// Trigger list parsing / formatting
// ---------------------------------------------------------------------------

export type TriggerListStyle = 'csv' | 'lines';

/** Which separator each trigger kind uses in the editor. Wildcard error patterns and phrases may contain commas. */
export function triggerListStyle(kind: SkillTriggerKind): TriggerListStyle {
  return kind === 'paths' || kind === 'keywords' ? 'csv' : 'lines';
}

function splitTopLevelCommas(line: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let quote: '"' | "'" | null = null;
  let current = '';
  for (const ch of line) {
    if (quote) {
      if (ch === quote) quote = null;
      current += ch;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      current += ch;
      continue;
    }
    if (ch === '{' || ch === '[' || ch === '(') depth += 1;
    if ((ch === '}' || ch === ']' || ch === ')') && depth > 0) depth -= 1;
    if (ch === ',' && depth === 0) {
      parts.push(current);
      current = '';
      continue;
    }
    current += ch;
  }
  parts.push(current);
  return parts;
}

function stripWrappingQuotes(value: string): string {
  const v = value.trim();
  if (v.length >= 2 && ((v.startsWith('"') && v.endsWith('"')) || (v.startsWith("'") && v.endsWith("'")))) {
    return v.slice(1, -1).trim();
  }
  return v;
}

/**
 * Parses an editor text field into a clean trigger list.
 * - `csv` (default): splits on newlines and top-level commas, so `**\/*.{ts,tsx}` stays one glob.
 * - `lines`: splits on newlines only (error wildcard patterns and semantic phrases may contain commas).
 * Strips list bullets and wrapping quotes, drops empties, de-duplicates (case-insensitive
 * when requested), and caps each entry and the total count.
 */
export function parseTriggerList(
  text: string,
  opts?: { style?: TriggerListStyle; caseInsensitive?: boolean; max?: number },
): string[] {
  const style = opts?.style ?? 'csv';
  const max = opts?.max ?? SKILL_LIMITS.triggersPerKind;
  const raw: string[] = [];
  for (const line of text.split(/\r?\n/)) {
    const cleaned = line.replace(/^\s*(?:[-*•]\s+)/, '');
    if (style === 'csv') raw.push(...splitTopLevelCommas(cleaned));
    else raw.push(cleaned);
  }
  const items = raw
    .map(stripWrappingQuotes)
    .map((item) => Array.from(item).slice(0, SKILL_LIMITS.triggerChars).join('').trim());
  return normalizeStringList(items, { caseInsensitive: opts?.caseInsensitive }).slice(0, max);
}

export function formatTriggerList(list: ReadonlyArray<string> | null | undefined, style: TriggerListStyle = 'csv'): string {
  if (!list || list.length === 0) return '';
  return list.join(style === 'csv' ? ', ' : '\n');
}

export function parseTriggerKind(kind: SkillTriggerKind, text: string): string[] {
  return parseTriggerList(text, {
    style: triggerListStyle(kind),
    caseInsensitive: kind === 'keywords' || kind === 'semantic_phrases',
    max: SKILL_TRIGGER_KIND_LIMITS[kind],
  });
}

/**
 * Validates one `error_patterns` entry against the server's bounded linear-time wildcard matcher
 * (`ErrorPattern::compile` in `bridge-server`): supports `*`, `.*`, `.+`, `.`, leading `^`,
 * trailing `$`, and `\` escapes, and rejects content-free patterns with zero literal characters
 * (e.g. `.*`, `*`, `^$`) that would otherwise match every turn and be dropped server-side.
 */
export function validateErrorPattern(raw: string): ParseResult<string> {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: 'Error pattern must not be empty.' };
  }
  let body = trimmed.startsWith('^') ? trimmed.slice(1) : trimmed;
  if (body.endsWith('$') && !body.endsWith('\\$')) {
    body = body.slice(0, -1);
  }
  const chars = Array.from(body);
  let literalCount = 0;
  for (let i = 0; i < chars.length; i += 1) {
    const ch = chars[i];
    if (ch === '\\') {
      if (i + 1 < chars.length) {
        i += 1;
        literalCount += 1;
      }
    } else if (ch === '.') {
      if (chars[i + 1] === '*' || chars[i + 1] === '+') {
        i += 1;
      }
    } else if (ch === '*') {
      // wildcard
    } else {
      literalCount += 1;
    }
  }
  if (literalCount === 0) {
    return {
      ok: false,
      error: `Error pattern must include at least one literal character (wildcards alone are rejected): ${trimmed}`,
    };
  }
  return { ok: true, value: trimmed };
}

// ---------------------------------------------------------------------------
// Trigger summaries
// ---------------------------------------------------------------------------

export interface SkillTriggerChip {
  kind: SkillTriggerKind;
  label: string;
  shortLabel: string;
  icon: SkillIconName;
  count: number;
  preview: string[];
  overflow: number;
}

export interface SkillTriggerSummary {
  total: number;
  hasAny: boolean;
  chips: SkillTriggerChip[];
  /** e.g. `"2 paths · 1 keyword · 3 semantic"` or `"No triggers"`. */
  line: string;
}

const TRIGGER_KIND_META: Record<SkillTriggerKind, { label: string; singular: string; plural: string; icon: SkillIconName }> = {
  paths: { label: 'Paths', singular: 'path', plural: 'paths', icon: 'file' },
  keywords: { label: 'Keywords', singular: 'keyword', plural: 'keywords', icon: 'hash' },
  error_patterns: { label: 'Errors', singular: 'error', plural: 'errors', icon: 'alert' },
  semantic_phrases: { label: 'Semantic', singular: 'semantic', plural: 'semantic', icon: 'sparkles' },
};

export function formatTriggerKindLabel(kind: SkillTriggerKind): string {
  return TRIGGER_KIND_META[kind].label;
}

export function summarizeSkillTriggers(
  triggers: SkillTriggers | null | undefined,
  previewLimit = 2,
): SkillTriggerSummary {
  const normalized = normalizeSkillTriggers(triggers);
  const chips: SkillTriggerChip[] = [];
  let total = 0;
  for (const kind of SKILL_TRIGGER_KINDS) {
    const list = normalized[kind];
    if (list.length === 0) continue;
    total += list.length;
    const meta = TRIGGER_KIND_META[kind];
    const limit = Math.max(0, previewLimit);
    chips.push({
      kind,
      label: meta.label,
      shortLabel: `${list.length} ${list.length === 1 ? meta.singular : meta.plural}`,
      icon: meta.icon,
      count: list.length,
      preview: list.slice(0, limit),
      overflow: Math.max(0, list.length - limit),
    });
  }
  return {
    total,
    hasAny: total > 0,
    chips,
    line: chips.length === 0 ? 'No triggers' : chips.map((c) => c.shortLabel).join(' · '),
  };
}

// ---------------------------------------------------------------------------
// SKILL.md v2 Markdown + YAML serializer (client-side preview)
// ---------------------------------------------------------------------------

const YAML_RESERVED = /^(?:true|false|yes|no|on|off|null|~)$/i;
const YAML_PLAIN_SAFE = /^[A-Za-z_][A-Za-z0-9_ .\/()+@-]*$/;

/** Emits a YAML scalar: plain when unambiguous, otherwise double-quoted with JSON escapes. */
export function yamlScalar(value: string): string {
  if (
    value.length > 0 &&
    YAML_PLAIN_SAFE.test(value) &&
    !YAML_RESERVED.test(value) &&
    value === value.trim() &&
    !/\s#/.test(value)
  ) {
    return value;
  }
  return JSON.stringify(value);
}

function yamlList(indent: string, key: string, items: ReadonlyArray<string>): string[] {
  if (items.length === 0) return [];
  return [`${indent}${key}:`, ...items.map((item) => `${indent}  - ${yamlScalar(item)}`)];
}

function yamlEvalCases(indent: string, key: string, cases: ReadonlyArray<SkillEvalCase>): string[] {
  if (cases.length === 0) return [];
  const lines = [`${indent}${key}:`];
  for (const c of cases) {
    lines.push(`${indent}  - query: ${yamlScalar(c.query)}`);
    if (c.touched_paths && c.touched_paths.length > 0) {
      lines.push(`${indent}    touched_paths: [${c.touched_paths.map(yamlScalar).join(', ')}]`);
    }
    if (c.mode) lines.push(`${indent}    mode: ${c.mode}`);
  }
  return lines;
}

export interface SkillMarkdownInput {
  name: string;
  description?: string;
  modes?: ReadonlyArray<SkillMode>;
  enabled?: boolean;
  body: string;
  activation?: Partial<SkillActivationConfig> | null;
  triggers?: Partial<SkillTriggers> | null;
  evals?: Partial<SkillEvals> | null;
}

/**
 * Renders a clean `bridge-skill/v2` Open-Knowledge `SKILL.md` (YAML front matter + Markdown
 * body). Empty trigger kinds and eval lists are omitted; the activation block is always
 * written so the file is explicit about how it fires.
 */
export function formatSkillV2Markdown(input: SkillMarkdownInput): string {
  const activation = normalizeSkillActivation(input.activation ?? undefined);
  const triggers = normalizeSkillTriggers(input.triggers ?? undefined);
  const evals = normalizeSkillEvals(input.evals ?? undefined);
  const modes = (input.modes ?? []).filter(isSkillTurnMode);
  const lines: string[] = ['---', `schema: ${SKILL_SCHEMA_V2}`, `name: ${yamlScalar(input.name.trim())}`];
  const description = (input.description ?? '').trim();
  if (description) lines.push(`description: ${yamlScalar(description)}`);
  lines.push(`modes: [${modes.join(', ')}]`);
  lines.push(`enabled: ${input.enabled === false ? 'false' : 'true'}`);
  lines.push('activation:');
  lines.push(`  mode: ${activation.mode}`);
  lines.push(`  min_similarity: ${formatSimilarity(activation.min_similarity_bps)}`);
  lines.push(`  priority: ${activation.priority}`);
  if (activation.max_inject_chars) lines.push(`  max_inject_chars: ${activation.max_inject_chars}`);
  const triggerLines = SKILL_TRIGGER_KINDS.flatMap((kind) => yamlList('  ', kind, triggers[kind]));
  if (triggerLines.length > 0) lines.push('triggers:', ...triggerLines);
  const evalLines = [
    ...yamlEvalCases('  ', 'should_fire', evals.should_fire),
    ...yamlEvalCases('  ', 'must_not_fire', evals.must_not_fire),
  ];
  if (evalLines.length > 0) lines.push('evals:', ...evalLines);
  lines.push('---');
  const body = input.body.replace(/\s+$/, '');
  return `${lines.join('\n')}\n${body}${body ? '\n' : ''}`;
}

// ---------------------------------------------------------------------------
// Editor draft (pure, testable)
// ---------------------------------------------------------------------------

export type SkillCreateScope = 'project' | 'hub_global';

export interface SkillDraft {
  editingId: string | null;
  editingSource: SkillSource | null;
  scope: SkillCreateScope;
  name: string;
  description: string;
  modes: SkillMode[];
  body: string;
  enabled: boolean;
  activationMode: SkillActivationMode;
  pathsText: string;
  keywordsText: string;
  errorPatternsText: string;
  semanticText: string;
  similarityText: string;
  priorityText: string;
  /** Preserved untouched from the edited skill (the editor does not edit evals yet). */
  evals: SkillEvals;
  maxInjectChars: number | null;
}

export function createEmptySkillDraft(scope: SkillCreateScope = 'project'): SkillDraft {
  return {
    editingId: null,
    editingSource: null,
    scope,
    name: '',
    description: '',
    modes: [],
    body: '',
    enabled: true,
    activationMode: 'always',
    pathsText: '',
    keywordsText: '',
    errorPatternsText: '',
    semanticText: '',
    similarityText: formatSimilarity(DEFAULT_SKILL_MIN_SIMILARITY_BPS),
    priorityText: String(DEFAULT_SKILL_PRIORITY),
    evals: { should_fire: [], must_not_fire: [] },
    maxInjectChars: null,
  };
}

export function skillDraftFromSkill(raw: ProjectSkill): SkillDraft {
  const skill = normalizeProjectSkill(raw);
  const activation = normalizeSkillActivation(skill.activation);
  const triggers = normalizeSkillTriggers(skill.triggers);
  return {
    editingId: skill.id,
    editingSource: skill.source,
    scope: skill.source === 'hub_global' ? 'hub_global' : 'project',
    name: skill.name,
    description: skill.description ?? '',
    modes: [...skill.modes],
    body: skill.body,
    enabled: skill.enabled,
    activationMode: activation.mode,
    pathsText: formatTriggerList(triggers.paths, triggerListStyle('paths')),
    keywordsText: formatTriggerList(triggers.keywords, triggerListStyle('keywords')),
    errorPatternsText: formatTriggerList(triggers.error_patterns, triggerListStyle('error_patterns')),
    semanticText: formatTriggerList(triggers.semantic_phrases, triggerListStyle('semantic_phrases')),
    similarityText: formatSimilarity(activation.min_similarity_bps),
    priorityText: String(activation.priority),
    evals: normalizeSkillEvals(skill.evals),
    maxInjectChars: activation.max_inject_chars ?? null,
  };
}

export function draftTriggers(draft: SkillDraft): SkillTriggers {
  return {
    paths: parseTriggerKind('paths', draft.pathsText),
    keywords: parseTriggerKind('keywords', draft.keywordsText),
    error_patterns: parseTriggerKind('error_patterns', draft.errorPatternsText),
    semantic_phrases: parseTriggerKind('semantic_phrases', draft.semanticText),
  };
}

/** Best-effort activation for previews: invalid numbers fall back to defaults. */
export function draftActivationPreview(draft: SkillDraft): SkillActivationConfig {
  const sim = parseSimilarityInput(draft.similarityText);
  const pri = parsePriorityInput(draft.priorityText);
  return {
    mode: draft.activationMode,
    min_similarity_bps: sim.ok ? sim.value : DEFAULT_SKILL_MIN_SIMILARITY_BPS,
    priority: pri.ok ? pri.value : DEFAULT_SKILL_PRIORITY,
    max_inject_chars: draft.maxInjectChars,
  };
}

export function formatDraftMarkdown(draft: SkillDraft): string {
  return formatSkillV2Markdown({
    name: draft.name,
    description: draft.description,
    modes: draft.modes,
    enabled: draft.enabled,
    body: draft.body.trim(),
    activation: draftActivationPreview(draft),
    triggers: draftTriggers(draft),
    evals: draft.evals,
  });
}

function charLen(value: string): number {
  return Array.from(value).length;
}

/**
 * Validates an editor draft and builds the create/update payload. `existing` is the list of
 * skills already visible, used to block duplicate names within the same scope.
 */
export function validateSkillDraft(
  draft: SkillDraft,
  existing: ReadonlyArray<ProjectSkill> = [],
): ParseResult<CreateProjectSkillInput> {
  const name = draft.name.trim();
  const description = draft.description.trim();
  const body = draft.body.trim();
  if (!name) return { ok: false, error: 'Skill name is required.' };
  if (charLen(name) > SKILL_LIMITS.nameChars) {
    return { ok: false, error: `Skill name must be at most ${SKILL_LIMITS.nameChars} characters.` };
  }
  if (charLen(description) > SKILL_LIMITS.descriptionChars) {
    return { ok: false, error: `Description must be at most ${SKILL_LIMITS.descriptionChars} characters.` };
  }
  if (!body) return { ok: false, error: 'Markdown playbook body is required.' };
  if (charLen(body) > SKILL_LIMITS.bodyChars) {
    return {
      ok: false,
      error: `Playbook body must be at most ${SKILL_LIMITS.bodyChars.toLocaleString('en-US')} characters.`,
    };
  }
  const sim = parseSimilarityInput(draft.similarityText);
  if (!sim.ok) return sim;
  const pri = parsePriorityInput(draft.priorityText);
  if (!pri.ok) return pri;
  const triggerFields: ReadonlyArray<{ kind: SkillTriggerKind; text: string; label: string }> = [
    { kind: 'paths', text: draft.pathsText, label: 'Path globs' },
    { kind: 'keywords', text: draft.keywordsText, label: 'Keywords' },
    { kind: 'error_patterns', text: draft.errorPatternsText, label: 'Error patterns' },
    { kind: 'semantic_phrases', text: draft.semanticText, label: 'Semantic phrases' },
  ];
  for (const field of triggerFields) {
    const limit = SKILL_TRIGGER_KIND_LIMITS[field.kind];
    const parsed = parseTriggerList(field.text, {
      style: triggerListStyle(field.kind),
      caseInsensitive: field.kind === 'keywords' || field.kind === 'semantic_phrases',
      max: limit + 1,
    });
    if (parsed.length > limit) {
      return { ok: false, error: `${field.label} may have at most ${limit} entries.` };
    }
  }
  const triggers = draftTriggers(draft);
  const anyTrigger = SKILL_TRIGGER_KINDS.some((kind) => triggers[kind].length > 0);
  if (draft.activationMode === 'triggered' && !anyTrigger) {
    return {
      ok: false,
      error: 'Triggered skills need at least one path glob, keyword, error pattern, or semantic phrase.',
    };
  }
  for (const pattern of triggers.error_patterns) {
    const check = validateErrorPattern(pattern);
    if (!check.ok) return check;
  }
  const targetSource: SkillSource =
    draft.editingSource ?? (draft.scope === 'hub_global' ? 'hub_global' : 'admin');
  const dup = existing.find(
    (s) =>
      s.id !== draft.editingId &&
      s.source === targetSource &&
      s.name.trim().toLowerCase() === name.toLowerCase(),
  );
  if (dup) {
    const where = targetSource === 'hub_global' ? 'Hub-global' : 'project';
    return { ok: false, error: `A ${where} skill named "${dup.name}" already exists.` };
  }
  return {
    ok: true,
    value: {
      name,
      description,
      modes: [...draft.modes],
      body,
      enabled: draft.enabled,
      activation: {
        mode: draft.activationMode,
        min_similarity_bps: sim.value,
        priority: pri.value,
        max_inject_chars: draft.maxInjectChars,
      },
      triggers,
      evals: draft.evals,
    },
  };
}

// ---------------------------------------------------------------------------
// Filters & grouping
// ---------------------------------------------------------------------------

export type SkillSourceFilter = 'all' | SkillSource;
export type SkillActivationFilter = 'all' | SkillActivationMode;

export interface SkillFilterState {
  source: SkillSourceFilter;
  activation: SkillActivationFilter;
}

export function filterSkills(
  skills: ReadonlyArray<ProjectSkill>,
  filter: SkillFilterState,
): ProjectSkill[] {
  return skills.filter((skill) => {
    if (filter.source !== 'all' && skill.source !== filter.source) return false;
    const mode = normalizeSkillActivation(skill.activation).mode;
    if (filter.activation !== 'all' && mode !== filter.activation) return false;
    return true;
  });
}

export function countSkillsBySource(skills: ReadonlyArray<ProjectSkill>): Record<SkillSource, number> {
  const counts: Record<SkillSource, number> = {
    hub_global: 0,
    admin: 0,
    repo: 0,
    external_registry: 0,
  };
  for (const s of skills) if (isSkillSource(s.source)) counts[s.source] += 1;
  return counts;
}

export function countSkillsByActivation(
  skills: ReadonlyArray<ProjectSkill>,
): Record<SkillActivationMode, number> {
  const counts: Record<SkillActivationMode, number> = { always: 0, triggered: 0, manual: 0 };
  for (const s of skills) counts[normalizeSkillActivation(s.activation).mode] += 1;
  return counts;
}

/** Same-name precedence inside one project: project admin > repo > Hub global > external registry. */
export const SKILL_SOURCE_PRECEDENCE: Record<SkillSource, number> = {
  admin: 4,
  repo: 3,
  hub_global: 2,
  external_registry: 1,
};

/** Returns the higher-precedence skill that shadows `skill` by name, if any. */
export function findShadowingSkill(
  skill: ProjectSkill,
  skills: ReadonlyArray<ProjectSkill>,
): ProjectSkill | null {
  const key = skill.name.trim().toLowerCase();
  let best: ProjectSkill | null = null;
  for (const other of skills) {
    if (other.id === skill.id || other.name.trim().toLowerCase() !== key) continue;
    if (SKILL_SOURCE_PRECEDENCE[other.source] <= SKILL_SOURCE_PRECEDENCE[skill.source]) continue;
    if (!best || SKILL_SOURCE_PRECEDENCE[other.source] > SKILL_SOURCE_PRECEDENCE[best.source]) best = other;
  }
  return best;
}

// ---------------------------------------------------------------------------
// Live Skill Trigger Tester
// ---------------------------------------------------------------------------

export interface SkillTriggerTestDraft {
  query: string;
  mode: SkillMode | null;
  touchedPathsText: string;
  includeAlways: boolean;
  maxTriggered?: number;
}

export function buildSkillTriggerTestRequest(
  draft: SkillTriggerTestDraft,
): ParseResult<SkillTriggerTestInput> {
  const query = draft.query.trim();
  if (!query) return { ok: false, error: 'Enter a sample query to test.' };
  const touched = parseTriggerList(draft.touchedPathsText, { style: 'csv', max: 64 });
  const max = draft.maxTriggered ?? DEFAULT_MAX_TRIGGERED_SKILLS;
  const payload: SkillTriggerTestInput = {
    query,
    mode: draft.mode,
    include_always: draft.includeAlways,
    max_triggered: clampInt(max, 1, 10),
  };
  if (touched.length > 0) payload.touched_paths = touched;
  return { ok: true, value: payload };
}

function nonNegativeInt(value: unknown): number {
  const n = finiteNumber(value);
  return n === null || n < 0 ? 0 : Math.round(n);
}

export function normalizeSkillTriggerMatch(raw: unknown): SkillTriggerMatch | null {
  if (!isRecord(raw) || typeof raw.skill_id !== 'string') return null;
  const cosine = finiteNumber(raw.cosine_score);
  return {
    skill_id: raw.skill_id,
    name: typeof raw.name === 'string' ? raw.name : raw.skill_id,
    description: typeof raw.description === 'string' ? raw.description : '',
    source: isSkillSource(raw.source) ? raw.source : 'admin',
    activation_mode: isSkillActivationMode(raw.activation_mode) ? raw.activation_mode : 'always',
    priority: finiteNumber(raw.priority) ?? DEFAULT_SKILL_PRIORITY,
    score: finiteNumber(raw.score) ?? 0,
    cosine_score: cosine,
    matched_paths: normalizeStringList(raw.matched_paths),
    matched_keywords: normalizeStringList(raw.matched_keywords),
    matched_errors: normalizeStringList(raw.matched_errors),
    reason: typeof raw.reason === 'string' ? raw.reason : '',
    estimated_chars: nonNegativeInt(raw.estimated_chars),
  };
}

export function normalizeSkillTriggerTestResponse(
  raw: unknown,
  projectSlug: string,
): SkillTriggerTestResponse {
  const rec = isRecord(raw) ? raw : {};
  const active = Array.isArray(rec.active_skills)
    ? rec.active_skills
        .map(normalizeSkillTriggerMatch)
        .filter((m): m is SkillTriggerMatch => m !== null)
    : [];
  return {
    project_slug: typeof rec.project_slug === 'string' && rec.project_slug ? rec.project_slug : projectSlug,
    active_skills: active,
    evaluated_count: nonNegativeInt(rec.evaluated_count),
    triggered_count: nonNegativeInt(rec.triggered_count),
    always_count: nonNegativeInt(rec.always_count),
    embedding_mode: typeof rec.embedding_mode === 'string' && rec.embedding_mode ? rec.embedding_mode : 'unknown',
    prompt_section: typeof rec.prompt_section === 'string' ? rec.prompt_section : null,
  };
}

export function formatCosineScore(score: number | null | undefined): string | null {
  if (score === null || score === undefined || !Number.isFinite(score)) return null;
  return `cos ${score.toFixed(2)}`;
}

export function formatEmbeddingModeLabel(mode: string): string {
  switch (mode) {
    case 'cosine':
      return 'Hybrid (Cosine)';
    case 'hybrid':
      return 'Hybrid (deterministic + embeddings)';
    case 'deterministic_only':
    case 'deterministic':
    case 'lexical':
    case 'disabled':
      return 'Deterministic only';
    case 'embeddings':
    case 'semantic':
      return 'Embeddings';
    default:
      return mode || 'Unknown';
  }
}

export interface SkillTestSummary {
  fired: number;
  headline: string;
  emptyState: boolean;
}

export function summarizeSkillTriggerTest(res: SkillTriggerTestResponse): SkillTestSummary {
  const fired = res.active_skills.length;
  return {
    fired,
    emptyState: fired === 0,
    headline:
      fired === 0
        ? `No skills fired · ${res.evaluated_count} evaluated`
        : `${fired} ${fired === 1 ? 'skill' : 'skills'} active · ${res.triggered_count} triggered · ${res.always_count} always-on · ${res.evaluated_count} evaluated`,
  };
}

// ---------------------------------------------------------------------------
// RBAC
// ---------------------------------------------------------------------------

type CallerLike = Pick<CallerInfo, 'role'> | null | undefined;

/** Creating, editing, deleting, overriding, and re-indexing skills is admin-only. */
export function canManageSkills(caller: CallerLike): boolean {
  return caller?.role === 'admin';
}

/** Repo and external registry skills are read-only; admin and Hub skills are editable by admins. */
export function canEditSkillContent(skill: Pick<ProjectSkill, 'source'>, caller: CallerLike): boolean {
  return canManageSkills(caller) && skill.source !== 'repo' && skill.source !== 'external_registry';
}

export function canDeleteSkill(skill: Pick<ProjectSkill, 'source'>, caller: CallerLike): boolean {
  return canEditSkillContent(skill, caller);
}

/** Per-project opt-out / re-enable applies to inherited skills: Hub-global, repo, and external registry. */
export function canToggleProjectSkillOverride(
  skill: Pick<ProjectSkill, 'source'>,
  caller: CallerLike,
): boolean {
  return (
    canManageSkills(caller) &&
    (skill.source === 'hub_global' || skill.source === 'repo' || skill.source === 'external_registry')
  );
}

export function canCreateGlobalSkill(caller: CallerLike): boolean {
  return canManageSkills(caller);
}

/** Any project viewer may dry-run the trigger tester (read-only). */
export function canTestSkillTriggers(caller: CallerLike): boolean {
  return Boolean(caller);
}
