/**
 * Pure helpers for Context M5: Deterministic Skill Evals, Pinned External Skill Registries,
 * and Playbook -> Skill + Eval Promotion.
 *
 * No React / React Native imports so the module runs directly under `node --test`.
 */
import type {
  CallerInfo,
  CreateExternalSkillRegistryInput,
  ProjectMemory,
  ProjectSkill,
  ProjectSkillEvalReport,
  SkillActivationMode,
  SkillEvalCaseResult,
  SkillEvalResult,
  SkillMode,
  SkillSource,
} from '../types/bridge';
import type { ParseResult, SkillBadgeTone } from './skill-triggers';

// ---------------------------------------------------------------------------
// External Skill Registry Draft & Validation
// ---------------------------------------------------------------------------

export type ExternalSkillRegistryScope = 'project' | 'global';

export interface ExternalSkillRegistryDraft {
  scope: ExternalSkillRegistryScope;
  name: string;
  repoUrl: string;
  pinnedCommitSha: string;
  subdir: string;
  enabled: boolean;
}

export const REGISTRY_LIMITS = Object.freeze({
  nameChars: 80,
  repoUrlChars: 512,
  subdirChars: 200,
});

const SHA_40_HEX_RE = /^[0-9a-f]{40}$/i;
const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/;
const ALLOWED_REPO_URL_RE = /^(?:https:\/\/|ssh:\/\/|file:\/\/|git@[^\s:@/]+:)/i;
const WINDOWS_DRIVE_RE = /^[a-zA-Z]:/;

export function createEmptyRegistryDraft(
  scope: ExternalSkillRegistryScope = 'project',
): ExternalSkillRegistryDraft {
  return {
    scope,
    name: '',
    repoUrl: '',
    pinnedCommitSha: '',
    subdir: '',
    enabled: true,
  };
}

export function shortCommitSha(sha: string | null | undefined, len = 7): string {
  if (!sha || typeof sha !== 'string') return '';
  const trimmed = sha.trim();
  return trimmed.length <= len ? trimmed : trimmed.slice(0, len);
}

/**
 * Validates a new or edited External Skill Registry draft:
 * - Name: non-empty, <= 80 chars, no control chars
 * - Repo URL: non-empty, <= 512 chars, no leading `-` (blocks git flag injection),
 *   no whitespace or control chars, no `ext::`, safe git transport scheme (`https://`,
 *   `ssh://`, `file://`, or `git@host:path`)
 * - Pinned commit SHA: strict 40-char hexadecimal SHA (lowercased)
 * - Subdir (optional): safe relative path, no leading `/` or `\`, no `..` traversal,
 *   no drive prefix or control chars
 */
export function validateExternalSkillRegistryDraft(
  draft: ExternalSkillRegistryDraft,
): ParseResult<CreateExternalSkillRegistryInput> {
  const name = draft.name.trim();
  if (!name) {
    return { ok: false, error: 'Registry name is required.' };
  }
  if (CONTROL_CHAR_RE.test(name)) {
    return { ok: false, error: 'Registry name must not contain control characters.' };
  }
  if (Array.from(name).length > REGISTRY_LIMITS.nameChars) {
    return { ok: false, error: `Registry name must be at most ${REGISTRY_LIMITS.nameChars} characters.` };
  }

  const repoUrl = draft.repoUrl.trim();
  if (!repoUrl) {
    return { ok: false, error: 'Repository URL is required.' };
  }
  if (repoUrl.startsWith('-')) {
    return { ok: false, error: 'Repository URL must not start with "-".' };
  }
  if (/\s/.test(repoUrl) || CONTROL_CHAR_RE.test(repoUrl)) {
    return { ok: false, error: 'Repository URL must not contain whitespace or control characters.' };
  }
  if (/^ext::/i.test(repoUrl)) {
    return { ok: false, error: 'Repository URL scheme "ext::" is not allowed.' };
  }
  if (!ALLOWED_REPO_URL_RE.test(repoUrl)) {
    return {
      ok: false,
      error: 'Repository URL must start with https://, ssh://, file://, or git@host:path.',
    };
  }
  if (Array.from(repoUrl).length > REGISTRY_LIMITS.repoUrlChars) {
    return { ok: false, error: `Repository URL must be at most ${REGISTRY_LIMITS.repoUrlChars} characters.` };
  }

  const sha = draft.pinnedCommitSha.trim().toLowerCase();
  if (!sha) {
    return { ok: false, error: 'Pinned 40-character commit SHA is required.' };
  }
  if (!SHA_40_HEX_RE.test(sha)) {
    return { ok: false, error: 'Pinned commit SHA must be an exact 40-character hexadecimal SHA.' };
  }

  const rawSubdir = draft.subdir.trim();
  let subdir: string | undefined;
  if (rawSubdir) {
    if (CONTROL_CHAR_RE.test(rawSubdir)) {
      return { ok: false, error: 'Subdirectory must not contain control characters.' };
    }
    if (rawSubdir.startsWith('/') || rawSubdir.startsWith('\\')) {
      return { ok: false, error: 'Subdirectory must be a relative path (no leading "/").' };
    }
    if (WINDOWS_DRIVE_RE.test(rawSubdir)) {
      return { ok: false, error: 'Subdirectory must be a relative path (no drive prefix).' };
    }
    if (Array.from(rawSubdir).length > REGISTRY_LIMITS.subdirChars) {
      return { ok: false, error: `Subdirectory must be at most ${REGISTRY_LIMITS.subdirChars} characters.` };
    }
    const segments = rawSubdir.split(/[\\/]+/);
    if (segments.some((seg) => seg === '..')) {
      return { ok: false, error: 'Subdirectory must not contain ".." path traversal.' };
    }
    const cleaned = segments.filter((seg) => seg.length > 0 && seg !== '.').join('/');
    if (cleaned) {
      subdir = cleaned;
    }
  }

  const value: CreateExternalSkillRegistryInput = {
    name,
    repo_url: repoUrl,
    pinned_commit_sha: sha,
    enabled: draft.enabled,
  };
  if (subdir) {
    value.subdir = subdir;
  }
  return { ok: true, value };
}

// ---------------------------------------------------------------------------
// Deterministic Skill Evals Formatting & Normalization
// ---------------------------------------------------------------------------

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isSkillSourceValue(value: unknown): value is SkillSource {
  return (
    value === 'repo' ||
    value === 'admin' ||
    value === 'hub_global' ||
    value === 'external_registry'
  );
}

function isSkillActivationModeValue(value: unknown): value is SkillActivationMode {
  return value === 'always' || value === 'triggered' || value === 'manual';
}

function isSkillTurnModeValue(value: unknown): value is SkillMode {
  return value === 'build' || value === 'review' || value === 'plan' || value === 'health_check';
}

function cleanStringList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== 'string') continue;
    const trimmed = item.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function nonNegativeInt(value: unknown): number {
  const n = finiteNumber(value);
  return n === null || n < 0 ? 0 : Math.round(n);
}

function ratioNumber(value: unknown, fallback = 0): number {
  const n = finiteNumber(value);
  if (n === null) return fallback;
  return Math.min(1, Math.max(0, n));
}

export function countSkillEvalCases(skill: Pick<ProjectSkill, 'evals'> | null | undefined): number {
  if (!skill || !isRecord(skill.evals)) return 0;
  const countValid = (list: unknown) =>
    Array.isArray(list)
      ? list.filter((c) => isRecord(c) && typeof c.query === 'string' && c.query.trim().length > 0).length
      : 0;
  return countValid(skill.evals.should_fire) + countValid(skill.evals.must_not_fire);
}

/** Formats a `[0, 1]` ratio as a clean percentage string (e.g., `1.0` -> `"100%"`, `0.954` -> `"95.4%"`). */
export function formatPercent(ratio: number | null | undefined, digits = 1): string {
  if (ratio === null || ratio === undefined || !Number.isFinite(ratio)) return '—';
  const clamped = Math.min(1, Math.max(0, ratio));
  const pct = clamped * 100;
  const fixed = pct.toFixed(Math.max(0, Math.round(digits)));
  return `${Number(fixed)}%`;
}

export function evalStatusTone(passed: boolean, totalCases = 1): SkillBadgeTone {
  if (totalCases <= 0) return 'muted';
  return passed ? 'success' : 'danger';
}

export interface EvalSummaryMeta {
  label: string;
  headline: string;
  tone: SkillBadgeTone;
  passed: boolean;
  empty: boolean;
}

export function formatEvalSummary(report: ProjectSkillEvalReport): EvalSummaryMeta {
  if (report.total_skills_evaluated === 0 || report.total_cases === 0) {
    return {
      label: 'No eval cases',
      headline:
        report.total_skills_evaluated === 0
          ? 'No skills with eval cases found'
          : `${report.total_skills_evaluated} ${report.total_skills_evaluated === 1 ? 'skill' : 'skills'} checked · 0 eval cases`,
      tone: 'muted',
      passed: report.all_passed,
      empty: true,
    };
  }
  const skillLabel = `${report.skills_passed}/${report.total_skills_evaluated} ${report.total_skills_evaluated === 1 ? 'skill' : 'skills'}`;
  const caseLabel = `${report.passed_cases}/${report.total_cases} ${report.total_cases === 1 ? 'case' : 'cases'}`;
  if (report.all_passed) {
    return {
      label: 'All Passed',
      headline: `${skillLabel} passed · ${caseLabel} passed`,
      tone: 'success',
      passed: true,
      empty: false,
    };
  }
  return {
    label: `${report.failed_cases} Failed`,
    headline: `${skillLabel} passed · ${report.failed_cases} of ${report.total_cases} cases failed`,
    tone: 'danger',
    passed: false,
    empty: false,
  };
}

function normalizeEvalCaseResult(raw: unknown): SkillEvalCaseResult | null {
  if (!isRecord(raw) || typeof raw.query !== 'string') return null;
  const cosine = finiteNumber(raw.cosine_score);
  return {
    query: raw.query,
    touched_paths: cleanStringList(raw.touched_paths),
    mode: isSkillTurnModeValue(raw.mode) ? raw.mode : null,
    expected_fire: raw.expected_fire === true,
    actual_fire: raw.actual_fire === true,
    passed: raw.passed === true,
    score: finiteNumber(raw.score) ?? 0,
    cosine_score: cosine,
    reason: typeof raw.reason === 'string' ? raw.reason : '',
  };
}

function normalizeSkillEvalResult(raw: unknown): SkillEvalResult | null {
  if (!isRecord(raw) || typeof raw.skill_id !== 'string') return null;
  const cases = Array.isArray(raw.cases)
    ? raw.cases.map(normalizeEvalCaseResult).filter((c): c is SkillEvalCaseResult => c !== null)
    : [];
  const totalCases = nonNegativeInt(raw.total_cases);
  const passedCases = nonNegativeInt(raw.passed_cases);
  const failedCases = nonNegativeInt(raw.failed_cases);
  return {
    skill_id: raw.skill_id,
    skill_name: typeof raw.skill_name === 'string' && raw.skill_name ? raw.skill_name : raw.skill_id,
    source: isSkillSourceValue(raw.source) ? raw.source : 'admin',
    activation_mode: isSkillActivationModeValue(raw.activation_mode) ? raw.activation_mode : 'triggered',
    total_cases: totalCases || cases.length,
    passed_cases: passedCases,
    failed_cases: failedCases,
    precision: ratioNumber(raw.precision, 1),
    recall: ratioNumber(raw.recall, 1),
    false_fire_rate: ratioNumber(raw.false_fire_rate, 0),
    passed: raw.passed === true,
    cases,
  };
}

export function normalizeProjectSkillEvalReport(
  raw: unknown,
  projectSlug: string,
): ProjectSkillEvalReport {
  const rec = isRecord(raw) ? raw : {};
  const skills = Array.isArray(rec.skills)
    ? rec.skills.map(normalizeSkillEvalResult).filter((s): s is SkillEvalResult => s !== null)
    : [];
  return {
    project_slug:
      typeof rec.project_slug === 'string' && rec.project_slug ? rec.project_slug : projectSlug,
    total_skills_evaluated: nonNegativeInt(rec.total_skills_evaluated),
    skills_passed: nonNegativeInt(rec.skills_passed),
    skills_failed: nonNegativeInt(rec.skills_failed),
    total_cases: nonNegativeInt(rec.total_cases),
    passed_cases: nonNegativeInt(rec.passed_cases),
    failed_cases: nonNegativeInt(rec.failed_cases),
    overall_precision: ratioNumber(rec.overall_precision, 1),
    overall_recall: ratioNumber(rec.overall_recall, 1),
    overall_false_fire_rate: ratioNumber(rec.overall_false_fire_rate, 0),
    all_passed: rec.all_passed === true,
    duration_ms: nonNegativeInt(rec.duration_ms),
    embedding_mode:
      typeof rec.embedding_mode === 'string' && rec.embedding_mode ? rec.embedding_mode : 'unknown',
    skills,
  };
}

// ---------------------------------------------------------------------------
// Playbook -> Skill Promotion Helpers
// ---------------------------------------------------------------------------

export interface PromotedSkillMeta {
  promoted: boolean;
  skillId: string | null;
  skillPath: string | null;
  promotedAt: string | null;
}

export function getPromotedSkillMeta(
  memory: Pick<ProjectMemory, 'meta'> | null | undefined,
): PromotedSkillMeta {
  const meta = memory && isRecord(memory.meta) ? memory.meta : null;
  const rawId = meta && typeof meta.promoted_skill_id === 'string' ? meta.promoted_skill_id.trim() : '';
  const rawPath =
    meta && typeof meta.promoted_skill_path === 'string' ? meta.promoted_skill_path.trim() : '';
  const rawAt =
    meta && typeof meta.promoted_at === 'string' ? meta.promoted_at.trim() : '';
  const skillId = rawId || null;
  const skillPath = rawPath || null;
  return {
    promoted: Boolean(skillId || skillPath),
    skillId,
    skillPath,
    promotedAt: rawAt || null,
  };
}

/**
 * Returns true when an admin may promote a memory into a `SKILL.md` v2 triggered skill:
 * requires Admin role and a non-hidden, non-`needs_review` `playbook` memory.
 */
export function canPromoteMemoryToSkill(
  memory:
    | (Pick<ProjectMemory, 'kind' | 'recall'> & Partial<Pick<ProjectMemory, 'confidence'>>)
    | null
    | undefined,
  caller: Pick<CallerInfo, 'role'> | null | undefined,
): boolean {
  if (caller?.role !== 'admin') return false;
  if (!memory) return false;
  if (memory.confidence === 'needs_review') return false;
  return memory.kind === 'playbook' && memory.recall !== 'hidden';
}

export function suggestSkillNameFromPlaybook(
  memory: Pick<ProjectMemory, 'slug' | 'title'> | null | undefined,
): string {
  if (!memory) return '';
  const source = (memory.slug || memory.title || '').trim().toLowerCase();
  const cleaned = source
    .replace(/^playbook[-_\s]+/, '')
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);
  return cleaned || 'promoted-playbook';
}
