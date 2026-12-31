// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import { summarizeEffectiveSkills } from '../src/lib/project-skills.ts';
import {
  canPromoteMemoryToSkill,
  countSkillEvalCases,
  createEmptyRegistryDraft,
  evalStatusTone,
  formatEvalSummary,
  formatPercent,
  getPromotedSkillMeta,
  normalizeProjectSkillEvalReport,
  shortCommitSha,
  suggestSkillNameFromPlaybook,
  validateExternalSkillRegistryDraft,
} from '../src/lib/skill-evals.ts';
import {
  canDeleteSkill,
  canEditSkillContent,
  canToggleProjectSkillOverride,
  countSkillsBySource,
  findShadowingSkill,
  formatSkillSourceMeta,
  isSkillSource,
  normalizeProjectSkill,
  SKILL_SOURCES,
} from '../src/lib/skill-triggers.ts';

const ADMIN = { role: 'admin' };
const AGENT = { role: 'agent' };
const READ_ONLY = { role: 'read_only' };
const VALID_SHA = 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678';

function sampleSkill(overrides = {}) {
  return {
    id: 'sk-ext-1',
    project_slug: 'demo',
    name: 'sqlite-recovery',
    description: 'Diagnose SQLite busy lock issues',
    modes: ['build'],
    body: '# Steps\nCheck WAL mode.',
    enabled: true,
    source: 'external_registry',
    ...overrides,
  };
}

// ---------------------------------------------------------------------------
// External Skill Registry Validation
// ---------------------------------------------------------------------------

test('validateExternalSkillRegistryDraft: accepts valid project & global drafts and normalizes SHA/subdir', () => {
  const res = validateExternalSkillRegistryDraft({
    ...createEmptyRegistryDraft('project'),
    name: '  team-playbooks  ',
    repoUrl: '  https://github.com/example-org/skills-pack.git  ',
    pinnedCommitSha: `  ${VALID_SHA.toUpperCase()}  `,
    subdir: 'skills/rust/./diagnostics/',
    enabled: true,
  });
  assert.equal(res.ok, true);
  assert.deepEqual(res.value, {
    name: 'team-playbooks',
    repo_url: 'https://github.com/example-org/skills-pack.git',
    pinned_commit_sha: VALID_SHA,
    subdir: 'skills/rust/diagnostics',
    enabled: true,
  });

  // SSH git@ URL and omitted subdir
  const ssh = validateExternalSkillRegistryDraft({
    ...createEmptyRegistryDraft('global'),
    name: 'global-pack',
    repoUrl: 'git@github.com:example-org/global-skills.git',
    pinnedCommitSha: VALID_SHA,
    subdir: '   ',
    enabled: false,
  });
  assert.equal(ssh.ok, true);
  assert.equal(ssh.value.subdir, undefined);
  assert.equal(ssh.value.enabled, false);
});

test('validateExternalSkillRegistryDraft: enforces strict 40-char hex commit SHA', () => {
  const base = {
    ...createEmptyRegistryDraft(),
    name: 'pack',
    repoUrl: 'https://github.com/example-org/pack.git',
  };
  for (const badSha of ['', '   ', 'main', 'v1.2.3', 'a1b2c3d', `${VALID_SHA}0`, `${VALID_SHA.slice(0, 39)}g`]) {
    const res = validateExternalSkillRegistryDraft({ ...base, pinnedCommitSha: badSha });
    assert.equal(res.ok, false, `expected SHA reject for ${JSON.stringify(badSha)}`);
  }
});

test('validateExternalSkillRegistryDraft: blocks leading "-", whitespace, ext::, and unsafe repo URLs', () => {
  const base = {
    ...createEmptyRegistryDraft(),
    name: 'pack',
    pinnedCommitSha: VALID_SHA,
  };
  const badUrls = [
    '',
    '   ',
    '--upload-pack=touch /tmp/pwn',
    '-oProxyCommand=evil',
    'https://github.com/org/repo.git --config core.sshCommand=sh',
    'https://github.com/org/repo with spaces.git',
    'http://github.com/org/repo.git',
    'git://github.com/org/repo.git',
    'ext::sh -c id',
    'javascript:alert(1)',
    'relative/local/path',
  ];
  for (const repoUrl of badUrls) {
    const res = validateExternalSkillRegistryDraft({ ...base, repoUrl });
    assert.equal(res.ok, false, `expected repo_url reject for ${JSON.stringify(repoUrl)}`);
  }
});

test('validateExternalSkillRegistryDraft: blocks path traversal (..), leading "/", and drive prefixes in subdir', () => {
  const base = {
    ...createEmptyRegistryDraft(),
    name: 'pack',
    repoUrl: 'https://github.com/example-org/pack.git',
    pinnedCommitSha: VALID_SHA,
  };
  const badSubdirs = [
    '/etc/passwd',
    '\\windows\\system32',
    '..',
    '../secrets',
    'skills/../../outside',
    'skills\\..\\outside',
    'C:\\skills',
    'skills/\u0000bad',
  ];
  for (const subdir of badSubdirs) {
    const res = validateExternalSkillRegistryDraft({ ...base, subdir });
    assert.equal(res.ok, false, `expected subdir reject for ${JSON.stringify(subdir)}`);
  }

  // Subdir length limit matches backend MAX_REGISTRY_SUBDIR_CHARS (200)
  const exactMax = validateExternalSkillRegistryDraft({ ...base, subdir: 'a'.repeat(200) });
  assert.equal(exactMax.ok, true);
  const overMax = validateExternalSkillRegistryDraft({ ...base, subdir: 'a'.repeat(201) });
  assert.equal(overMax.ok, false);
});

test('shortCommitSha truncates cleanly', () => {
  assert.equal(shortCommitSha(VALID_SHA), 'a1b2c3d');
  assert.equal(shortCommitSha(VALID_SHA, 10), 'a1b2c3d4e5');
  assert.equal(shortCommitSha('abc'), 'abc');
  assert.equal(shortCommitSha(null), '');
});

// ---------------------------------------------------------------------------
// external_registry Source Metadata, Precedence & Override RBAC
// ---------------------------------------------------------------------------

test('external_registry source metadata, normalization, counts, and precedence', () => {
  assert.equal(isSkillSource('external_registry'), true);
  assert.ok(SKILL_SOURCES.includes('external_registry'));

  const meta = formatSkillSourceMeta('external_registry');
  assert.equal(meta.label, 'Registry');
  assert.equal(meta.icon, 'layers');
  assert.ok(meta.glyph.length > 0);
  assert.ok(meta.description.toLowerCase().includes('pinned'));

  const ext = normalizeProjectSkill(sampleSkill());
  assert.equal(ext.source, 'external_registry');

  const counts = countSkillsBySource([
    ext,
    normalizeProjectSkill(sampleSkill({ id: 'sk-a', source: 'admin' })),
    normalizeProjectSkill(sampleSkill({ id: 'sk-r', source: 'repo' })),
    normalizeProjectSkill(sampleSkill({ id: 'sk-g', source: 'hub_global' })),
  ]);
  assert.deepEqual(counts, { admin: 1, repo: 1, external_registry: 1, hub_global: 1 });

  // Precedence: admin > repo > hub_global > external_registry
  const hub = sampleSkill({ id: 'h', name: 'shared', source: 'hub_global' });
  const reg = sampleSkill({ id: 'e', name: 'shared', source: 'external_registry' });
  const repo = sampleSkill({ id: 'r', name: 'shared', source: 'repo' });
  const admin = sampleSkill({ id: 'a', name: 'shared', source: 'admin' });
  assert.equal(findShadowingSkill(reg, [hub, reg]).id, 'h');
  assert.equal(findShadowingSkill(hub, [hub, reg]), null);
  assert.equal(findShadowingSkill(hub, [hub, reg, repo]).id, 'r');
  assert.equal(findShadowingSkill(reg, [hub, reg, repo]).id, 'r');
  assert.equal(findShadowingSkill(reg, [hub, reg, admin]).id, 'a');

  // Effective skill summary respects hub_global > external_registry precedence and opt-out
  assert.deepEqual(
    summarizeEffectiveSkills([
      sampleSkill({ id: 'e1', name: 'pack-a', source: 'external_registry', enabled: true }),
      sampleSkill({ id: 'e2', name: 'pack-b', source: 'external_registry', enabled: true, overridden_disabled: true }),
      sampleSkill({ id: 'h1', name: 'pack-a', source: 'hub_global', enabled: true, overridden_disabled: true }),
    ]),
    { active: 0, total: 2 },
  );
  assert.deepEqual(
    summarizeEffectiveSkills([
      sampleSkill({ id: 'e1', name: 'pack-a', source: 'external_registry', enabled: true, overridden_disabled: true }),
      sampleSkill({ id: 'e2', name: 'pack-b', source: 'external_registry', enabled: true }),
      sampleSkill({ id: 'h1', name: 'pack-a', source: 'hub_global', enabled: true }),
    ]),
    { active: 2, total: 2 },
  );
});

test('external_registry RBAC: read-only content, admin-only per-project override opt-out', () => {
  const reg = { source: 'external_registry' };
  assert.equal(canEditSkillContent(reg, ADMIN), false);
  assert.equal(canDeleteSkill(reg, ADMIN), false);
  assert.equal(canToggleProjectSkillOverride(reg, ADMIN), true);
  assert.equal(canToggleProjectSkillOverride(reg, AGENT), false);
  assert.equal(canToggleProjectSkillOverride(reg, READ_ONLY), false);
  assert.equal(canToggleProjectSkillOverride(reg, null), false);
});

// ---------------------------------------------------------------------------
// Eval Report Formatting & Normalization
// ---------------------------------------------------------------------------

test('formatPercent / evalStatusTone / countSkillEvalCases', () => {
  assert.equal(formatPercent(1), '100%');
  assert.equal(formatPercent(0), '0%');
  assert.equal(formatPercent(0.954), '95.4%');
  assert.equal(formatPercent(0.5, 0), '50%');
  assert.equal(formatPercent(1.5), '100%');
  assert.equal(formatPercent(-0.2), '0%');
  assert.equal(formatPercent(null), '—');
  assert.equal(formatPercent(Number.NaN), '—');

  assert.equal(evalStatusTone(true, 4), 'success');
  assert.equal(evalStatusTone(false, 4), 'danger');
  assert.equal(evalStatusTone(true, 0), 'muted');

  assert.equal(
    countSkillEvalCases({
      evals: {
        should_fire: [{ query: 'a' }, { query: '  ' }],
        must_not_fire: [{ query: 'b' }, { query: 'c' }],
      },
    }),
    3,
  );
  assert.equal(countSkillEvalCases({ evals: undefined }), 0);
});

test('formatEvalSummary & normalizeProjectSkillEvalReport handle passing, failing, and empty reports', () => {
  const passing = normalizeProjectSkillEvalReport(
    {
      project_slug: 'demo',
      total_skills_evaluated: 3,
      skills_passed: 3,
      skills_failed: 0,
      total_cases: 12,
      passed_cases: 12,
      failed_cases: 0,
      overall_precision: 1.0,
      overall_recall: 1.0,
      overall_false_fire_rate: 0.0,
      all_passed: true,
      duration_ms: 14,
      embedding_mode: 'cosine',
      skills: [
        {
          skill_id: 'sk-1',
          skill_name: 'sqlite-locks',
          source: 'external_registry',
          activation_mode: 'triggered',
          total_cases: 2,
          passed_cases: 2,
          failed_cases: 0,
          precision: 1.0,
          recall: 1.0,
          false_fire_rate: 0.0,
          passed: true,
          cases: [
            {
              query: 'SQLITE_BUSY on write',
              touched_paths: ['crates/store/src/db.rs'],
              mode: 'build',
              expected_fire: true,
              actual_fire: true,
              passed: true,
              score: 1.25,
              cosine_score: 0.78,
              reason: 'keyword: SQLITE_BUSY',
            },
          ],
        },
      ],
    },
    'demo',
  );

  assert.equal(passing.skills[0].source, 'external_registry');
  assert.equal(passing.skills[0].cases[0].cosine_score, 0.78);
  const passSummary = formatEvalSummary(passing);
  assert.equal(passSummary.label, 'All Passed');
  assert.equal(passSummary.tone, 'success');
  assert.equal(passSummary.empty, false);
  assert.match(passSummary.headline, /3\/3 skills passed · 12\/12 cases passed/);

  const failing = {
    ...passing,
    skills_passed: 2,
    skills_failed: 1,
    passed_cases: 10,
    failed_cases: 2,
    all_passed: false,
  };
  const failSummary = formatEvalSummary(failing);
  assert.equal(failSummary.label, '2 Failed');
  assert.equal(failSummary.tone, 'danger');
  assert.match(failSummary.headline, /2 of 12 cases failed/);

  const empty = normalizeProjectSkillEvalReport(null, 'demo');
  assert.equal(empty.project_slug, 'demo');
  assert.equal(empty.skills.length, 0);
  const emptySummary = formatEvalSummary(empty);
  assert.equal(emptySummary.empty, true);
  assert.equal(emptySummary.tone, 'muted');
  assert.equal(emptySummary.label, 'No eval cases');
});

// ---------------------------------------------------------------------------
// Playbook -> Skill Promotion RBAC & Metadata
// ---------------------------------------------------------------------------

test('canPromoteMemoryToSkill: admin-only on non-hidden, non-needs_review playbook memories (including repo)', () => {
  const playbookAmbient = { kind: 'playbook', recall: 'ambient', confidence: 'confirmed' };
  const playbookPinned = { kind: 'playbook', recall: 'pinned', confidence: 'inferred' };
  const playbookIndexed = { kind: 'playbook', recall: 'indexed', confidence: 'confirmed' };
  const playbookRepo = { kind: 'playbook', recall: 'ambient', source: 'repo', confidence: 'confirmed' };
  const playbookNeedsReview = { kind: 'playbook', recall: 'ambient', confidence: 'needs_review' };
  const playbookHidden = { kind: 'playbook', recall: 'hidden', confidence: 'confirmed' };
  const convention = { kind: 'convention', recall: 'ambient', confidence: 'confirmed' };
  const checkpoint = { kind: 'checkpoint', recall: 'ambient', confidence: 'confirmed' };

  assert.equal(canPromoteMemoryToSkill(playbookAmbient, ADMIN), true);
  assert.equal(canPromoteMemoryToSkill(playbookPinned, ADMIN), true);
  assert.equal(canPromoteMemoryToSkill(playbookIndexed, ADMIN), true);
  assert.equal(canPromoteMemoryToSkill(playbookRepo, ADMIN), true);
  assert.equal(canPromoteMemoryToSkill(playbookNeedsReview, ADMIN), false);
  assert.equal(canPromoteMemoryToSkill(playbookHidden, ADMIN), false);
  assert.equal(canPromoteMemoryToSkill(convention, ADMIN), false);
  assert.equal(canPromoteMemoryToSkill(checkpoint, ADMIN), false);

  assert.equal(canPromoteMemoryToSkill(playbookAmbient, AGENT), false);
  assert.equal(canPromoteMemoryToSkill(playbookAmbient, READ_ONLY), false);
  assert.equal(canPromoteMemoryToSkill(playbookAmbient, null), false);
  assert.equal(canPromoteMemoryToSkill(null, ADMIN), false);
});

test('getPromotedSkillMeta detects promoted_skill_id and promoted_skill_path', () => {
  assert.deepEqual(getPromotedSkillMeta({ meta: {} }), {
    promoted: false,
    skillId: null,
    skillPath: null,
    promotedAt: null,
  });

  assert.deepEqual(
    getPromotedSkillMeta({
      meta: {
        promoted_skill_id: 'sk-99',
        promoted_skill_path: '.bridge/skills/sqlite-busy/SKILL.md',
        promoted_at: '2026-12-31T10:00:00Z',
      },
    }),
    {
      promoted: true,
      skillId: 'sk-99',
      skillPath: '.bridge/skills/sqlite-busy/SKILL.md',
      promotedAt: '2026-12-31T10:00:00Z',
    },
  );

  assert.equal(getPromotedSkillMeta({ meta: { promoted_skill_path: '.bridge/skills/x/SKILL.md' } }).promoted, true);
  assert.equal(getPromotedSkillMeta({ meta: { promoted_skill_id: '  ' } }).promoted, false);
});

test('suggestSkillNameFromPlaybook strips playbook prefix and kebab-cases cleanly', () => {
  assert.equal(
    suggestSkillNameFromPlaybook({ slug: 'playbook-sqlite-busy-locks', title: 'SQLite Busy Locks' }),
    'sqlite-busy-locks',
  );
  assert.equal(
    suggestSkillNameFromPlaybook({ slug: '', title: 'iOS Release Signing Debug!' }),
    'ios-release-signing-debug',
  );
  assert.equal(suggestSkillNameFromPlaybook(null), '');
});
