import type { ProjectSkill, SkillSource } from '@/types/bridge';

/** Same-name precedence inside one project: project admin > repo > Hub global > external registry. */
const PRECEDENCE: Record<SkillSource, number> = {
  admin: 4,
  repo: 3,
  hub_global: 2,
  external_registry: 1,
};

/**
 * Counts effective enabled and total skills after same-name override resolution,
 * mirroring `select_skills_for_mode` in `bridge-core`.
 *
 * Project admin skills take precedence over repo skills, which take precedence over
 * Hub-global defaults with the same trimmed lowercase name, so a disabled admin
 * suppression does not count the shadowed skill as active and an enabled override is
 * counted once rather than twice. Hub-global and repo skills an admin disabled for this
 * project (`overridden_disabled`) count toward the total but not as active.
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
    const rank = PRECEDENCE[skill.source] ?? 0;
    if (existing && (PRECEDENCE[existing.source] ?? 0) > rank) {
      continue;
    }
    byName.set(key, skill);
  }
  let active = 0;
  for (const skill of byName.values()) {
    if (skill.enabled && skill.overridden_disabled !== true) active += 1;
  }
  return { active, total: byName.size };
}
