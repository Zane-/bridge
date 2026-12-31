export type ProjectDetailTabKey = 'general' | 'permissions' | 'automations' | 'build';

export type ProjectDetailTabDotTone = 'accent' | 'warning' | 'success' | null;

export interface ProjectDetailTabDef {
  key: ProjectDetailTabKey;
  label: string;
}

export const DEFAULT_PROJECT_DETAIL_TAB: ProjectDetailTabKey = 'general';

export const PROJECT_DETAIL_TABS: readonly ProjectDetailTabDef[] = [
  { key: 'general', label: 'General' },
  { key: 'permissions', label: 'Permissions' },
  { key: 'automations', label: 'Automations' },
  { key: 'build', label: 'Build' },
];

export interface ProjectDetailTabIndicatorsInput {
  metaDirty: boolean;
  effectiveAutoMerge: boolean;
  activeAutopilotsCount: number;
  memoryNeedsReviewCount: number;
  verifySuitesCount: number;
}

/**
 * Resolves a subtle status dot tone for each Project Settings category tab so
 * unsaved edits, elevated permissions, pending memory reviews, or configured
 * verification suites stay visible without crowding narrow mobile tab labels.
 */
export function resolveProjectDetailTabDots(
  input: ProjectDetailTabIndicatorsInput,
): Record<ProjectDetailTabKey, ProjectDetailTabDotTone> {
  return {
    general: input.metaDirty ? 'accent' : null,
    permissions: input.effectiveAutoMerge ? 'warning' : null,
    automations:
      input.memoryNeedsReviewCount > 0
        ? 'warning'
        : input.activeAutopilotsCount > 0
          ? 'accent'
          : null,
    build: input.verifySuitesCount > 0 ? 'success' : null,
  };
}

/**
 * Preserves the selected tab when returning from a sub-view of the same project
 * (e.g. Autopilots -> back to Automations), and resets to `general` when switching
 * to a different project slug.
 */
export function resolveDetailTabForProject(
  previousSlug: string | null,
  nextSlug: string,
  previousTab: ProjectDetailTabKey,
): ProjectDetailTabKey {
  if (previousSlug && previousSlug.toLowerCase() === nextSlug.toLowerCase()) {
    return previousTab;
  }
  return DEFAULT_PROJECT_DETAIL_TAB;
}
