import type { DefaultBranchChecks } from '../types/bridge';

export type DefaultBranchChecksTone = 'success' | 'warning' | 'danger' | 'neutral';
export type DefaultBranchChecksIcon = 'check-circle' | 'clock' | 'alert' | 'code-branch';
export type NormalizedDefaultBranchStatus = 'green' | 'pending' | 'failing' | 'unknown';

export const MAX_VISIBLE_FAILED_CHECKS = 3;

export interface DefaultBranchChecksBadgeModel {
  branch: string;
  statusLabel: string;
  badgeLabel: string;
  tone: DefaultBranchChecksTone;
  icon: DefaultBranchChecksIcon;
  shortSha: string;
  isFailing: boolean;
}

export interface DefaultBranchFailureBannerModel {
  branch: string;
  shortSha: string;
  headline: string;
  failedChecks: string[];
  overflowCount: number;
  failedChecksSummary: string | null;
  pauseNotice: string;
  commitSummary: string | null;
  checkedAt: string | null;
}

function normalizeBranchName(branch?: string | null): string {
  const trimmed = branch?.trim();
  return trimmed ? trimmed : 'main';
}

function toShortSha(sha?: string | null, length = 8): string {
  const trimmed = sha?.trim() ?? '';
  return trimmed ? trimmed.slice(0, length) : '';
}

function capitalizeWord(value: string): string {
  if (!value) return '';
  return `${value.charAt(0).toUpperCase()}${value.slice(1)}`;
}

export function normalizeDefaultBranchStatus(
  status?: string | null,
): NormalizedDefaultBranchStatus {
  const norm = status?.trim().toLowerCase() ?? '';
  if (norm === 'green' || norm === 'passing' || norm === 'passed' || norm === 'success') {
    return 'green';
  }
  if (norm === 'failing' || norm === 'failed' || norm === 'failure' || norm === 'error') {
    return 'failing';
  }
  if (norm === 'pending' || norm === 'running' || norm === 'queued' || norm === 'in_progress') {
    return 'pending';
  }
  return 'unknown';
}

export function isDefaultBranchChecksFailing(checks?: DefaultBranchChecks | null): boolean {
  if (!checks) return false;
  return normalizeDefaultBranchStatus(checks.status) === 'failing';
}

export function formatDefaultBranchChecksBadge(
  checks?: DefaultBranchChecks | null,
): DefaultBranchChecksBadgeModel | null {
  if (!checks) return null;
  const rawStatus = checks.status?.trim() ?? '';
  if (!rawStatus) return null;

  const branch = normalizeBranchName(checks.branch);
  const shortSha = toShortSha(checks.sha);
  const normalized = normalizeDefaultBranchStatus(rawStatus);

  switch (normalized) {
    case 'green':
      return {
        branch,
        statusLabel: 'Green',
        badgeLabel: `${branch} CI · Green`,
        tone: 'success',
        icon: 'check-circle',
        shortSha,
        isFailing: false,
      };
    case 'pending':
      return {
        branch,
        statusLabel: 'Pending',
        badgeLabel: `${branch} CI · Pending`,
        tone: 'warning',
        icon: 'clock',
        shortSha,
        isFailing: false,
      };
    case 'failing':
      return {
        branch,
        statusLabel: 'Failing',
        badgeLabel: `${branch} CI · Failing`,
        tone: 'danger',
        icon: 'alert',
        shortSha,
        isFailing: true,
      };
    case 'unknown':
    default: {
      const statusLabel = capitalizeWord(rawStatus);
      return {
        branch,
        statusLabel,
        badgeLabel: `${branch} CI · ${statusLabel}`,
        tone: 'neutral',
        icon: 'code-branch',
        shortSha,
        isFailing: false,
      };
    }
  }
}

export function buildDefaultBranchFailureBanner(
  checks?: DefaultBranchChecks | null,
  maxChecks: number = MAX_VISIBLE_FAILED_CHECKS,
): DefaultBranchFailureBannerModel | null {
  if (!checks || !isDefaultBranchChecksFailing(checks)) return null;

  const branch = normalizeBranchName(checks.branch);
  const shortSha = toShortSha(checks.sha);
  const headline = shortSha ? `${branch} CI failing @ ${shortSha}` : `${branch} CI failing`;

  const cleaned: string[] = [];
  const seen = new Set<string>();
  for (const raw of checks.failed_checks ?? []) {
    const name = raw.trim();
    if (!name || seen.has(name)) continue;
    seen.add(name);
    cleaned.push(name);
  }

  const limit = Math.max(1, maxChecks);
  const failedChecks = cleaned.slice(0, limit);
  const overflowCount = Math.max(0, cleaned.length - failedChecks.length);
  const failedChecksSummary =
    failedChecks.length > 0
      ? overflowCount > 0
        ? `${failedChecks.join(', ')} +${overflowCount} more`
        : failedChecks.join(', ')
      : null;

  const commitSummary = checks.commit_summary?.trim() || null;
  const checkedAt = checks.checked_at?.trim() || null;

  return {
    branch,
    shortSha,
    headline,
    failedChecks,
    overflowCount,
    failedChecksSummary,
    pauseNotice: `Auto-merge paused until ${branch} is green`,
    commitSummary,
    checkedAt,
  };
}
