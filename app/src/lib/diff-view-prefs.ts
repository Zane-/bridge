export type DiffFontSize = 'sm' | 'md' | 'lg';

export interface DiffViewPrefs {
  /** Soft-wrap long code lines so no horizontal scrolling is required. */
  wrapLines: boolean;
  /** Render anchored review findings and line-anchored discussion comments inline inside the diff. */
  showInlineComments: boolean;
  /** Show old/new line number gutters on the left edge of each line. */
  showLineNumbers: boolean;
  /** Hide unchanged context lines (keeps lines with comments/findings/selection visible). */
  changesOnly: boolean;
  /** Filter out generated build bundles and package lockfiles from the file list. */
  hideGeneratedFiles: boolean;
  /** Monospace code size preset inside the diff viewer. */
  fontSize: DiffFontSize;
}

export const DIFF_VIEW_PREFS_STORAGE_KEY = 'bridge.diff_view_prefs.v1';

export function defaultDiffViewPrefs(isCompactPlatform: boolean): DiffViewPrefs {
  return {
    wrapLines: isCompactPlatform,
    showInlineComments: true,
    showLineNumbers: true,
    changesOnly: false,
    hideGeneratedFiles: false,
    fontSize: 'md',
  };
}

export function parseDiffViewPrefs(
  raw: string | null | undefined,
  defaults: DiffViewPrefs,
): DiffViewPrefs {
  if (!raw) return defaults;
  try {
    const parsed = JSON.parse(raw) as Partial<Record<keyof DiffViewPrefs, unknown>>;
    if (!parsed || typeof parsed !== 'object') return defaults;
    const fontSize: DiffFontSize =
      parsed.fontSize === 'sm' || parsed.fontSize === 'md' || parsed.fontSize === 'lg'
        ? parsed.fontSize
        : defaults.fontSize;
    return {
      wrapLines: typeof parsed.wrapLines === 'boolean' ? parsed.wrapLines : defaults.wrapLines,
      showInlineComments:
        typeof parsed.showInlineComments === 'boolean'
          ? parsed.showInlineComments
          : defaults.showInlineComments,
      showLineNumbers:
        typeof parsed.showLineNumbers === 'boolean'
          ? parsed.showLineNumbers
          : defaults.showLineNumbers,
      changesOnly:
        typeof parsed.changesOnly === 'boolean' ? parsed.changesOnly : defaults.changesOnly,
      hideGeneratedFiles:
        typeof parsed.hideGeneratedFiles === 'boolean'
          ? parsed.hideGeneratedFiles
          : defaults.hideGeneratedFiles,
      fontSize,
    };
  } catch {
    return defaults;
  }
}

export function countActiveDiffViewOverrides(
  prefs: DiffViewPrefs,
  defaults: DiffViewPrefs,
): number {
  let count = 0;
  if (prefs.wrapLines !== defaults.wrapLines) count += 1;
  if (prefs.showInlineComments !== defaults.showInlineComments) count += 1;
  if (prefs.showLineNumbers !== defaults.showLineNumbers) count += 1;
  if (prefs.changesOnly !== defaults.changesOnly) count += 1;
  if (prefs.hideGeneratedFiles !== defaults.hideGeneratedFiles) count += 1;
  if (prefs.fontSize !== defaults.fontSize) count += 1;
  return count;
}

export function diffFontMetrics(fontSize: DiffFontSize): {
  codeSize: number;
  lineHeight: number;
  gutterSize: number;
  gutterColWidth: number;
} {
  switch (fontSize) {
    case 'sm':
      return { codeSize: 10.5, lineHeight: 16, gutterSize: 10, gutterColWidth: 30 };
    case 'lg':
      return { codeSize: 13.5, lineHeight: 20, gutterSize: 11.5, gutterColWidth: 36 };
    case 'md':
    default:
      return { codeSize: 12, lineHeight: 18, gutterSize: 11, gutterColWidth: 34 };
  }
}

const GENERATED_BASENAMES = new Set([
  'Cargo.lock',
  'package-lock.json',
  'pnpm-lock.yaml',
  'yarn.lock',
  'Podfile.lock',
  'composer.lock',
  'Gemfile.lock',
  'poetry.lock',
  'uv.lock',
]);

export function isGeneratedOrLockFile(path: string): boolean {
  const norm = path.replace(/\\/g, '/').replace(/^\/+/, '');
  const parts = norm.split('/');
  const base = parts[parts.length - 1] ?? norm;
  if (GENERATED_BASENAMES.has(base)) return true;
  if (
    norm.startsWith('app/dist/') ||
    norm.includes('/dist/_expo/') ||
    norm.startsWith('dist/')
  ) {
    return true;
  }
  if (
    base.endsWith('.min.js') ||
    base.endsWith('.min.css') ||
    base.endsWith('.gen.ts') ||
    base.endsWith('.generated.ts') ||
    base.endsWith('.pb.go') ||
    base.endsWith('.snap')
  ) {
    return true;
  }
  return false;
}
