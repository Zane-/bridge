import type { ProjectSkill } from '@/types/bridge';

/**
 * Counts effective enabled and total skills after admin-over-repo override resolution,
 * mirroring `select_skills_for_mode` in `bridge-core`.
 *
 * Admin skills take precedence over repo skills with the same trimmed lowercase name,
 * so a disabled admin suppression does not count the shadowed repo skill as active and
 * an enabled override is counted once rather than twice.
 */
export function summarizeEffectiveSkills(skills: ReadonlyArray<ProjectSkill>): {
  active: number;
  total: number;
} {
  const byName = new Map<string, ProjectSkill>();
  for (const skill of skills) {
    const key = skill.name.trim().toLowerCase();
    if (!key) continue;
    const existing = byName.get(key);
    if (existing && existing.source === 'admin' && skill.source === 'repo') {
      continue;
    }
    byName.set(key, skill);
  }
  let active = 0;
  for (const skill of byName.values()) {
    if (skill.enabled) active += 1;
  }
  return { active, total: byName.size };
}
