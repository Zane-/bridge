// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import { summarizeEffectiveSkills } from '../src/lib/project-skills.ts';
import {
  bpsToSimilarity,
  buildSkillTriggerTestRequest,
  canCreateGlobalSkill,
  canDeleteSkill,
  canEditSkillContent,
  canManageSkills,
  canTestSkillTriggers,
  canToggleProjectSkillOverride,
  countSkillsByActivation,
  countSkillsBySource,
  createEmptySkillDraft,
  DEFAULT_SKILL_ACTIVATION,
  describeSkillDisabledState,
  draftTriggers,
  filterSkills,
  findShadowingSkill,
  formatCosineScore,
  formatDraftMarkdown,
  formatEmbeddingModeLabel,
  formatSimilarity,
  formatSkillActivationMeta,
  formatSkillSourceMeta,
  formatSkillV2Markdown,
  formatTriggerList,
  isSkillEffectivelyEnabled,
  normalizeProjectSkill,
  normalizeSkillActivation,
  normalizeSkillEvals,
  normalizeSkillTriggers,
  normalizeSkillTriggerTestResponse,
  parsePriorityInput,
  parseSimilarityInput,
  parseTriggerKind,
  parseTriggerList,
  similarityToBps,
  skillDraftFromSkill,
  SKILL_ACTIVATION_MODES,
  SKILL_LIMITS,
  SKILL_SOURCES,
  SKILL_TRIGGER_KIND_LIMITS,
  summarizeSkillTriggers,
  summarizeSkillTriggerTest,
  triggerListStyle,
  validateErrorPattern,
  validateSkillDraft,
  yamlScalar,
} from '../src/lib/skill-triggers.ts';

const ADMIN = { role: 'admin' };
const MEMBER = { role: 'member' };

function v1Skill(overrides = {}) {
  return {
    id: 'sk-1',
    project_slug: 'demo',
    name: 'rust-conventions',
    description: 'House Rust rules',
    modes: ['build'],
    body: '# Rules\n- no unwrap',
    enabled: true,
    source: 'admin',
    ...overrides,
  };
}

function v2Skill(overrides = {}) {
  return v1Skill({
    id: 'sk-2',
    name: 'release-signing-debug',
    source: 'hub_global',
    activation: { mode: 'triggered', min_similarity_bps: 7000, priority: 80 },
    triggers: {
      paths: ['ios/**', '**/*.pbxproj'],
      keywords: ['CodeSign'],
      error_patterns: ['errSecInternalComponent'],
      semantic_phrases: ['release build failing code signing'],
    },
    ...overrides,
  });
}

// ---------------------------------------------------------------------------
// v1 -> v2 normalization
// ---------------------------------------------------------------------------

test('normalizeProjectSkill: v1 skill defaults to always activation and empty triggers', () => {
  const s = normalizeProjectSkill(v1Skill());
  assert.deepEqual(s.activation, {
    mode: 'always',
    min_similarity_bps: 6200,
    priority: 50,
    max_inject_chars: null,
  });
  assert.deepEqual(s.triggers, { paths: [], keywords: [], error_patterns: [], semantic_phrases: [] });
  assert.deepEqual(s.evals, { should_fire: [], must_not_fire: [] });
  assert.equal(s.overridden_disabled, false);
  assert.equal(s.source, 'admin');
  assert.deepEqual(s.modes, ['build']);
});

test('normalizeProjectSkill: preserves v2 fields and trims/dedupes trigger lists', () => {
  const s = normalizeProjectSkill(
    v2Skill({
      triggers: {
        paths: [' ios/** ', 'ios/**', ''],
        keywords: ['CodeSign', 'codesign', 42],
        error_patterns: ['errSec.*'],
        semantic_phrases: ['A phrase', 'a phrase'],
      },
      overridden_disabled: true,
      intent_hash: 'abc',
    }),
  );
  assert.equal(s.activation.mode, 'triggered');
  assert.equal(s.activation.min_similarity_bps, 7000);
  assert.equal(s.activation.priority, 80);
  assert.deepEqual(s.triggers.paths, ['ios/**']);
  assert.deepEqual(s.triggers.keywords, ['CodeSign']);
  assert.deepEqual(s.triggers.semantic_phrases, ['A phrase']);
  assert.equal(s.overridden_disabled, true);
  assert.equal(s.intent_hash, 'abc');
});

test('normalizeProjectSkill: unknown source/modes fall back safely', () => {
  const s = normalizeProjectSkill(v1Skill({ source: 'weird', modes: ['build', 'nope'], enabled: undefined }));
  assert.equal(s.source, 'admin');
  assert.deepEqual(s.modes, ['build']);
  assert.equal(s.enabled, true);
});

test('normalizeSkillActivation: clamps out-of-range values and rejects bad modes', () => {
  assert.deepEqual(normalizeSkillActivation(undefined), { ...DEFAULT_SKILL_ACTIVATION });
  assert.deepEqual(normalizeSkillActivation({ mode: 'bogus', min_similarity_bps: 100, priority: 900 }), {
    mode: 'always',
    min_similarity_bps: 2500,
    priority: 100,
    max_inject_chars: null,
  });
  assert.equal(normalizeSkillActivation({ mode: 'manual', min_similarity_bps: 99999 }).min_similarity_bps, 9500);
  assert.equal(normalizeSkillActivation({ max_inject_chars: 1200 }).max_inject_chars, 1200);
  assert.equal(normalizeSkillActivation({ max_inject_chars: -5 }).max_inject_chars, null);
});

test('normalizeSkillTriggers / normalizeSkillEvals handle garbage input', () => {
  assert.deepEqual(normalizeSkillTriggers(null), {
    paths: [],
    keywords: [],
    error_patterns: [],
    semantic_phrases: [],
  });
  assert.deepEqual(normalizeSkillTriggers({ paths: 'ios/**' }).paths, []);
  const evals = normalizeSkillEvals({
    should_fire: [{ query: ' archive failed ', touched_paths: ['ios/x'], mode: 'build' }, { query: '' }, 7],
    must_not_fire: [{ query: 'unrelated', mode: 'nope' }],
  });
  assert.deepEqual(evals.should_fire, [{ query: 'archive failed', touched_paths: ['ios/x'], mode: 'build' }]);
  assert.deepEqual(evals.must_not_fire, [{ query: 'unrelated' }]);
});

test('isSkillEffectivelyEnabled and describeSkillDisabledState separate hub-wide enabled from project opt-out', () => {
  assert.equal(isSkillEffectivelyEnabled({ enabled: true }), true);
  assert.equal(isSkillEffectivelyEnabled({ enabled: true, overridden_disabled: true }), false);
  assert.equal(isSkillEffectivelyEnabled({ enabled: false, overridden_disabled: false }), false);

  // Opted-out Hub-global skill: canonically enabled=true, disabled only for this project.
  const optedOutHub = normalizeProjectSkill(v2Skill({ enabled: true, overridden_disabled: true }));
  assert.deepEqual(describeSkillDisabledState(optedOutHub), {
    canonicalDisabled: false,
    canonicalDisabledLabel: null,
    projectOverriddenDisabled: true,
    projectSwitchValue: false,
    projectSwitchDisabled: false,
  });
  // Editing an opted-out Hub-global skill preserves canonical enabled=true (never silently disables hub-wide).
  assert.equal(skillDraftFromSkill(optedOutHub).enabled, true);

  // Disabled hub-wide: shows "Disabled hub-wide" only, switch off and disabled.
  const disabledHub = normalizeProjectSkill(v2Skill({ enabled: false, overridden_disabled: false }));
  assert.deepEqual(describeSkillDisabledState(disabledHub), {
    canonicalDisabled: true,
    canonicalDisabledLabel: 'Disabled hub-wide',
    projectOverriddenDisabled: false,
    projectSwitchValue: false,
    projectSwitchDisabled: true,
  });

  // Disabled hub-wide with stale project override still reports hub-wide disabled cleanly.
  const disabledBoth = normalizeProjectSkill(v2Skill({ enabled: false, overridden_disabled: true }));
  assert.equal(describeSkillDisabledState(disabledBoth).canonicalDisabledLabel, 'Disabled hub-wide');
  assert.equal(describeSkillDisabledState(disabledBoth).projectOverriddenDisabled, false);
  assert.equal(describeSkillDisabledState(disabledBoth).projectSwitchDisabled, true);

  // Project-scoped disabled skill uses "Disabled".
  const disabledAdmin = normalizeProjectSkill(v1Skill({ enabled: false }));
  assert.equal(describeSkillDisabledState(disabledAdmin).canonicalDisabledLabel, 'Disabled');
});

// ---------------------------------------------------------------------------
// Source / activation metadata
// ---------------------------------------------------------------------------

test('source metadata labels: Hub Global / Project / Repo / Registry', () => {
  assert.deepEqual(
    SKILL_SOURCES.map((s) => formatSkillSourceMeta(s).label),
    ['Hub Global', 'Project', 'Repo', 'Registry'],
  );
  const hub = formatSkillSourceMeta('hub_global');
  assert.equal(hub.tone, 'success');
  assert.equal(hub.icon, 'broadcast');
  assert.ok(hub.glyph.length > 0);
  assert.equal(formatSkillSourceMeta('repo').icon, 'code-branch');
  assert.equal(formatSkillSourceMeta('admin').icon, 'shield');
  assert.equal(formatSkillSourceMeta('external_registry').icon, 'layers');
});

test('activation metadata labels: Always / Triggered / Manual', () => {
  assert.deepEqual(
    SKILL_ACTIVATION_MODES.map((m) => formatSkillActivationMeta(m).label),
    ['Always', 'Triggered', 'Manual'],
  );
  assert.equal(formatSkillActivationMeta('triggered').tone, 'warning');
  assert.equal(formatSkillActivationMeta('manual').tone, 'muted');
  for (const mode of SKILL_ACTIVATION_MODES) {
    const meta = formatSkillActivationMeta(mode);
    assert.ok(meta.description.length > 10);
    assert.ok(meta.glyph.length > 0);
  }
});

// ---------------------------------------------------------------------------
// Similarity / priority
// ---------------------------------------------------------------------------

test('similarity conversions round-trip and clamp', () => {
  assert.equal(bpsToSimilarity(6200), 0.62);
  assert.equal(similarityToBps(0.62), 6200);
  assert.equal(similarityToBps(0.1), 2500);
  assert.equal(similarityToBps(1), 9500);
  assert.equal(formatSimilarity(6200), '0.62');
  assert.equal(formatSimilarity(6250), '0.625');
  assert.equal(formatSimilarity(5000), '0.5');
});

test('parseSimilarityInput accepts decimals and percents within 0.25-0.95', () => {
  assert.deepEqual(parseSimilarityInput('0.7'), { ok: true, value: 7000 });
  assert.deepEqual(parseSimilarityInput('.62'), { ok: true, value: 6200 });
  assert.deepEqual(parseSimilarityInput('80%'), { ok: true, value: 8000 });
  assert.deepEqual(parseSimilarityInput(''), { ok: true, value: 6200 });
  assert.equal(parseSimilarityInput('0.2').ok, false);
  assert.equal(parseSimilarityInput('0.99').ok, false);
  assert.equal(parseSimilarityInput('abc').ok, false);
});

test('parsePriorityInput accepts whole numbers 0-100', () => {
  assert.deepEqual(parsePriorityInput('80'), { ok: true, value: 80 });
  assert.deepEqual(parsePriorityInput(''), { ok: true, value: 50 });
  assert.deepEqual(parsePriorityInput('0'), { ok: true, value: 0 });
  assert.equal(parsePriorityInput('101').ok, false);
  assert.equal(parsePriorityInput('-1').ok, false);
  assert.equal(parsePriorityInput('5.5').ok, false);
});

// ---------------------------------------------------------------------------
// Trigger list parsing
// ---------------------------------------------------------------------------

test('parseTriggerList: csv splits commas and newlines, trims, dedupes', () => {
  assert.deepEqual(parseTriggerList('ios/**, **/*.sql\n  scripts/deploy_ios*  ,ios/**'), [
    'ios/**',
    '**/*.sql',
    'scripts/deploy_ios*',
  ]);
  assert.deepEqual(parseTriggerList(''), []);
  assert.deepEqual(parseTriggerList(' , ,\n'), []);
});

test('parseTriggerList: keeps brace globs intact and strips quotes and bullets', () => {
  assert.deepEqual(parseTriggerList('src/**/*.{ts,tsx}, "a, b"'), ['src/**/*.{ts,tsx}', 'a, b']);
  assert.deepEqual(parseTriggerList('- ios/**\n* **/*.pbxproj\n• Podfile'), ['ios/**', '**/*.pbxproj', 'Podfile']);
});

test('parseTriggerList: lines style keeps commas, case-insensitive dedupe', () => {
  assert.deepEqual(
    parseTriggerList('No profiles for .* were found, retry\nerrSecInternalComponent', { style: 'lines' }),
    ['No profiles for .* were found, retry', 'errSecInternalComponent'],
  );
  assert.deepEqual(parseTriggerList('CodeSign, codesign, CODESIGN', { caseInsensitive: true }), ['CodeSign']);
});

test('parseTriggerList and parseTriggerKind enforce bridge-core per-kind caps (24 / 16)', () => {
  assert.equal(SKILL_LIMITS.paths, 24);
  assert.equal(SKILL_LIMITS.keywords, 24);
  assert.equal(SKILL_LIMITS.errorPatterns, 24);
  assert.equal(SKILL_LIMITS.semanticPhrases, 16);
  assert.deepEqual(SKILL_TRIGGER_KIND_LIMITS, {
    paths: 24,
    keywords: 24,
    error_patterns: 24,
    semantic_phrases: 16,
  });
  const text = Array.from({ length: 50 }, (_, i) => `k${i}`).join(',');
  assert.equal(parseTriggerList(text).length, 24);
  assert.equal(parseTriggerList(text, { max: 5 }).length, 5);
  const lines = Array.from({ length: 30 }, (_, i) => `entry ${i}`).join('\n');
  assert.equal(parseTriggerKind('paths', text).length, 24);
  assert.equal(parseTriggerKind('keywords', text).length, 24);
  assert.equal(parseTriggerKind('error_patterns', lines).length, 24);
  assert.equal(parseTriggerKind('semantic_phrases', lines).length, 16);
});

test('triggerListStyle / parseTriggerKind / formatTriggerList', () => {
  assert.equal(triggerListStyle('paths'), 'csv');
  assert.equal(triggerListStyle('keywords'), 'csv');
  assert.equal(triggerListStyle('error_patterns'), 'lines');
  assert.equal(triggerListStyle('semantic_phrases'), 'lines');
  assert.deepEqual(parseTriggerKind('keywords', 'A, a, B'), ['A', 'B']);
  assert.deepEqual(parseTriggerKind('semantic_phrases', 'one, with comma\ntwo'), ['one, with comma', 'two']);
  assert.equal(formatTriggerList(['a', 'b']), 'a, b');
  assert.equal(formatTriggerList(['a', 'b'], 'lines'), 'a\nb');
  assert.equal(formatTriggerList(undefined), '');
  // Round-trip
  const paths = ['ios/**', 'src/**/*.{ts,tsx}'];
  assert.deepEqual(parseTriggerList(formatTriggerList(paths)), paths);
});

// ---------------------------------------------------------------------------
// Trigger summaries
// ---------------------------------------------------------------------------

test('summarizeSkillTriggers: compact counts and preview pills', () => {
  const s = summarizeSkillTriggers(v2Skill().triggers, 1);
  assert.equal(s.total, 5);
  assert.equal(s.hasAny, true);
  assert.deepEqual(
    s.chips.map((c) => c.shortLabel),
    ['2 paths', '1 keyword', '1 error', '1 semantic'],
  );
  assert.deepEqual(s.chips[0].preview, ['ios/**']);
  assert.equal(s.chips[0].overflow, 1);
  assert.equal(s.line, '2 paths · 1 keyword · 1 error · 1 semantic');
});

test('summarizeSkillTriggers: empty/v1 skills', () => {
  const s = summarizeSkillTriggers(undefined);
  assert.equal(s.total, 0);
  assert.equal(s.hasAny, false);
  assert.deepEqual(s.chips, []);
  assert.equal(s.line, 'No triggers');
});

// ---------------------------------------------------------------------------
// SKILL.md v2 serializer
// ---------------------------------------------------------------------------

test('yamlScalar quotes only when needed', () => {
  assert.equal(yamlScalar('CodeSign'), 'CodeSign');
  assert.equal(yamlScalar('provisioning profile'), 'provisioning profile');
  assert.equal(yamlScalar('ios/**'), '"ios/**"');
  assert.equal(yamlScalar('**/*.pbxproj'), '"**/*.pbxproj"');
  assert.equal(yamlScalar('true'), '"true"');
  assert.equal(yamlScalar('null'), '"null"');
  assert.equal(yamlScalar('123'), '"123"');
  assert.equal(yamlScalar('a: b'), '"a: b"');
  assert.equal(yamlScalar('say "hi"'), '"say \\"hi\\""');
  assert.equal(yamlScalar(''), '""');
});

test('formatSkillV2Markdown renders full v2 front matter + body', () => {
  const md = formatSkillV2Markdown({
    ...v2Skill(),
    description: 'Diagnose and fix release signing.',
    evals: {
      should_fire: [{ query: 'archive failed with errSecInternalComponent', touched_paths: ['ios/App.pbxproj'] }],
      must_not_fire: [{ query: 'Fix SQLite FTS5 ranking', mode: 'build' }],
    },
  });
  const expected = [
    '---',
    'schema: bridge-skill/v2',
    'name: release-signing-debug',
    'description: Diagnose and fix release signing.',
    'modes: [build]',
    'enabled: true',
    'activation:',
    '  mode: triggered',
    '  min_similarity: 0.7',
    '  priority: 80',
    'triggers:',
    '  paths:',
    '    - "ios/**"',
    '    - "**/*.pbxproj"',
    '  keywords:',
    '    - CodeSign',
    '  error_patterns:',
    '    - errSecInternalComponent',
    '  semantic_phrases:',
    '    - release build failing code signing',
    'evals:',
    '  should_fire:',
    '    - query: archive failed with errSecInternalComponent',
    '      touched_paths: [ios/App.pbxproj]',
    '  must_not_fire:',
    '    - query: Fix SQLite FTS5 ranking',
    '      mode: build',
    '---',
    '# Rules',
    '- no unwrap',
    '',
  ].join('\n');
  assert.equal(md, expected);
});

test('formatSkillV2Markdown: v1 skill emits explicit always activation, no triggers/evals', () => {
  const md = formatSkillV2Markdown({ name: 'plain', modes: [], body: 'Body\n\n', enabled: false });
  assert.equal(
    md,
    [
      '---',
      'schema: bridge-skill/v2',
      'name: plain',
      'modes: []',
      'enabled: false',
      'activation:',
      '  mode: always',
      '  min_similarity: 0.62',
      '  priority: 50',
      '---',
      'Body',
      '',
    ].join('\n'),
  );
  assert.ok(!md.includes('triggers:'));
  assert.ok(!md.includes('evals:'));
});

test('formatSkillV2Markdown includes max_inject_chars when set', () => {
  const md = formatSkillV2Markdown({
    name: 'x',
    body: 'b',
    activation: { mode: 'manual', min_similarity_bps: 6200, priority: 10, max_inject_chars: 900 },
  });
  assert.ok(md.includes('  mode: manual\n'));
  assert.ok(md.includes('  max_inject_chars: 900\n'));
});

// ---------------------------------------------------------------------------
// Editor draft
// ---------------------------------------------------------------------------

test('skillDraftFromSkill round-trips into the same payload', () => {
  const skill = normalizeProjectSkill(v2Skill());
  const draft = skillDraftFromSkill(skill);
  assert.equal(draft.scope, 'hub_global');
  assert.equal(draft.editingSource, 'hub_global');
  assert.equal(draft.pathsText, 'ios/**, **/*.pbxproj');
  assert.equal(draft.errorPatternsText, 'errSecInternalComponent');
  assert.equal(draft.similarityText, '0.7');
  assert.equal(draft.priorityText, '80');
  assert.deepEqual(draftTriggers(draft), skill.triggers);
  const res = validateSkillDraft(draft, [skill]);
  assert.equal(res.ok, true);
  assert.deepEqual(res.value.activation, { mode: 'triggered', min_similarity_bps: 7000, priority: 80, max_inject_chars: null });
  assert.deepEqual(res.value.triggers, skill.triggers);
});

test('validateErrorPattern aligns with server wildcard ErrorPattern::compile', () => {
  assert.deepEqual(validateErrorPattern('*SQLITE_BUSY*'), { ok: true, value: '*SQLITE_BUSY*' });
  assert.deepEqual(validateErrorPattern('errSecInternalComponent'), { ok: true, value: 'errSecInternalComponent' });
  assert.deepEqual(validateErrorPattern('No profiles for .* were found'), {
    ok: true,
    value: 'No profiles for .* were found',
  });
  assert.deepEqual(validateErrorPattern('^errSec'), { ok: true, value: '^errSec' });
  assert.deepEqual(validateErrorPattern('cost was \\$5'), { ok: true, value: 'cost was \\$5' });
  assert.deepEqual(validateErrorPattern('\\$'), { ok: true, value: '\\$' });
  // Content-free wildcard-only patterns are rejected (server ErrorPattern::compile returns None).
  for (const bad of ['', '   ', '.*', '.+', '*', '***', '.', '...', '^$', '^.*$', '^.+$']) {
    assert.equal(validateErrorPattern(bad).ok, false, `expected reject for ${JSON.stringify(bad)}`);
  }
});

test('validateSkillDraft: required fields, triggered-without-triggers, wildcard error patterns, trigger caps, bad numbers', () => {
  const base = { ...createEmptySkillDraft(), name: 'n', body: 'b' };
  assert.equal(validateSkillDraft(base).ok, true);
  assert.match(validateSkillDraft({ ...base, name: ' ' }).error, /name is required/);
  assert.match(validateSkillDraft({ ...base, body: '' }).error, /body is required/);
  assert.match(validateSkillDraft({ ...base, name: 'x'.repeat(81) }).error, /at most 80/);
  assert.match(validateSkillDraft({ ...base, activationMode: 'triggered' }).error, /at least one/);
  // Wildcard patterns like *SQLITE_BUSY* pass (previously failed under new RegExp).
  const wildcardOk = validateSkillDraft({
    ...base,
    activationMode: 'triggered',
    errorPatternsText: '*SQLITE_BUSY*\nNo profiles for .* were found',
  });
  assert.equal(wildcardOk.ok, true);
  assert.deepEqual(wildcardOk.value.triggers.error_patterns, ['*SQLITE_BUSY*', 'No profiles for .* were found']);
  // Content-free wildcard patterns are rejected.
  assert.match(
    validateSkillDraft({ ...base, activationMode: 'triggered', errorPatternsText: '.*' }).error,
    /at least one literal character/,
  );
  assert.match(
    validateSkillDraft({ ...base, activationMode: 'triggered', errorPatternsText: '^$' }).error,
    /at least one literal character/,
  );
  assert.match(
    validateSkillDraft({ ...base, activationMode: 'triggered', errorPatternsText: '*' }).error,
    /at least one literal character/,
  );
  // Trigger per-kind caps match bridge-core (24 patterns, 16 semantic phrases).
  const tooManyPaths = Array.from({ length: 25 }, (_, i) => `dir${i}/**`).join(', ');
  assert.match(
    validateSkillDraft({ ...base, activationMode: 'triggered', pathsText: tooManyPaths }).error,
    /at most 24/,
  );
  const tooManySemantic = Array.from({ length: 17 }, (_, i) => `semantic intent ${i}`).join('\n');
  assert.match(
    validateSkillDraft({ ...base, activationMode: 'triggered', semanticText: tooManySemantic }).error,
    /at most 16/,
  );
  assert.match(validateSkillDraft({ ...base, similarityText: '0.1' }).error, /0.25 and 0.95/);
  assert.match(validateSkillDraft({ ...base, priorityText: '500' }).error, /between 0 and 100/);
  const ok = validateSkillDraft({ ...base, activationMode: 'triggered', keywordsText: 'SQLITE_BUSY' });
  assert.equal(ok.ok, true);
  assert.deepEqual(ok.value.triggers.keywords, ['SQLITE_BUSY']);
});

test('validateSkillDraft: duplicate names checked within the same scope only', () => {
  const existing = [normalizeProjectSkill(v1Skill({ id: 'a', name: 'Dup', source: 'admin' }))];
  const projectDraft = { ...createEmptySkillDraft('project'), name: 'dup', body: 'b' };
  assert.match(validateSkillDraft(projectDraft, existing).error, /project skill named "Dup"/);
  const globalDraft = { ...createEmptySkillDraft('hub_global'), name: 'dup', body: 'b' };
  assert.equal(validateSkillDraft(globalDraft, existing).ok, true);
  // Editing the same skill is not a duplicate of itself.
  const editDraft = skillDraftFromSkill(existing[0]);
  assert.equal(validateSkillDraft(editDraft, existing).ok, true);
});

test('formatDraftMarkdown previews the draft with defaults for invalid numbers', () => {
  const draft = {
    ...createEmptySkillDraft(),
    name: 'db-locks',
    body: 'Retry with backoff.',
    activationMode: 'triggered',
    keywordsText: 'SQLITE_BUSY',
    similarityText: 'oops',
  };
  const md = formatDraftMarkdown(draft);
  assert.ok(md.includes('  mode: triggered\n'));
  assert.ok(md.includes('  min_similarity: 0.62\n'));
  assert.ok(md.includes('  keywords:\n    - SQLITE_BUSY\n'));
  assert.ok(md.endsWith('---\nRetry with backoff.\n'));
});

// ---------------------------------------------------------------------------
// Filters, counts, shadowing
// ---------------------------------------------------------------------------

test('filterSkills / counts by source and activation', () => {
  const skills = [
    normalizeProjectSkill(v1Skill({ id: '1', source: 'admin' })),
    normalizeProjectSkill(v1Skill({ id: '2', source: 'repo' })),
    normalizeProjectSkill(v2Skill({ id: '3' })),
    normalizeProjectSkill(v2Skill({ id: '4', source: 'repo', activation: { mode: 'manual' } })),
  ];
  assert.deepEqual(countSkillsBySource(skills), { hub_global: 1, admin: 1, repo: 2, external_registry: 0 });
  assert.deepEqual(countSkillsByActivation(skills), { always: 2, triggered: 1, manual: 1 });
  assert.deepEqual(filterSkills(skills, { source: 'repo', activation: 'all' }).map((s) => s.id), ['2', '4']);
  assert.deepEqual(filterSkills(skills, { source: 'all', activation: 'triggered' }).map((s) => s.id), ['3']);
  assert.deepEqual(filterSkills(skills, { source: 'repo', activation: 'manual' }).map((s) => s.id), ['4']);
  assert.equal(filterSkills(skills, { source: 'all', activation: 'all' }).length, 4);
});

test('findShadowingSkill: project admin > repo > hub global', () => {
  const hub = v1Skill({ id: 'h', name: 'Same', source: 'hub_global' });
  const repo = v1Skill({ id: 'r', name: 'same', source: 'repo' });
  const admin = v1Skill({ id: 'a', name: 'SAME ', source: 'admin' });
  const all = [hub, repo, admin];
  assert.equal(findShadowingSkill(hub, all).id, 'a');
  assert.equal(findShadowingSkill(repo, all).id, 'a');
  assert.equal(findShadowingSkill(admin, all), null);
  assert.equal(findShadowingSkill(hub, [hub, repo]).id, 'r');
});

test('summarizeEffectiveSkills honours hub precedence and project overrides', () => {
  const skills = [
    v1Skill({ id: 'h1', name: 'shared', source: 'hub_global' }),
    v1Skill({ id: 'a1', name: 'shared', source: 'admin', enabled: false }),
    v1Skill({ id: 'h2', name: 'hub-only', source: 'hub_global', overridden_disabled: true }),
    v1Skill({ id: 'r1', name: 'repo-only', source: 'repo' }),
    v1Skill({ id: 'h3', name: 'repo-only', source: 'hub_global' }),
  ];
  // shared -> admin (disabled), hub-only -> disabled for project, repo-only -> repo (enabled)
  assert.deepEqual(summarizeEffectiveSkills(skills), { active: 1, total: 3 });
  // v1 behaviour unchanged: admin overrides repo regardless of order.
  assert.deepEqual(
    summarizeEffectiveSkills([
      v1Skill({ id: 'a', name: 'x', source: 'admin', enabled: true }),
      v1Skill({ id: 'r', name: 'x', source: 'repo', enabled: true }),
    ]),
    { active: 1, total: 1 },
  );
});

// ---------------------------------------------------------------------------
// Live Skill Trigger Tester
// ---------------------------------------------------------------------------

test('buildSkillTriggerTestRequest validates and shapes the payload', () => {
  assert.equal(buildSkillTriggerTestRequest({ query: '  ', mode: null, touchedPathsText: '', includeAlways: true }).ok, false);
  const res = buildSkillTriggerTestRequest({
    query: ' archive failed ',
    mode: 'build',
    touchedPathsText: 'ios/App.pbxproj\nscripts/deploy_ios.sh, ios/App.pbxproj',
    includeAlways: false,
  });
  assert.equal(res.ok, true);
  assert.deepEqual(res.value, {
    query: 'archive failed',
    mode: 'build',
    include_always: false,
    max_triggered: 3,
    touched_paths: ['ios/App.pbxproj', 'scripts/deploy_ios.sh'],
  });
  const noPaths = buildSkillTriggerTestRequest({ query: 'q', mode: null, touchedPathsText: '', includeAlways: true, maxTriggered: 99 });
  assert.equal(noPaths.value.touched_paths, undefined);
  assert.equal(noPaths.value.max_triggered, 10);
});

test('normalizeSkillTriggerTestResponse fills defaults and drops malformed matches', () => {
  const res = normalizeSkillTriggerTestResponse(
    {
      active_skills: [
        {
          skill_id: 'sk-2',
          name: 'release-signing-debug',
          source: 'hub_global',
          activation_mode: 'triggered',
          priority: 80,
          score: 1.25,
          cosine_score: 0.74,
          matched_paths: ['ios/**'],
          matched_keywords: ['CodeSign'],
          matched_errors: [],
          reason: 'path: ios/**, keyword: CodeSign, cosine=0.74',
          estimated_chars: 420,
        },
        { name: 'missing id' },
      ],
      evaluated_count: 8,
      triggered_count: 1,
      always_count: 2,
      embedding_mode: 'hybrid',
    },
    'demo',
  );
  assert.equal(res.project_slug, 'demo');
  assert.equal(res.active_skills.length, 1);
  assert.equal(res.active_skills[0].cosine_score, 0.74);
  assert.equal(res.active_skills[0].description, '');
  assert.equal(res.prompt_section, null);
  assert.equal(res.embedding_mode, 'hybrid');
  const summary = summarizeSkillTriggerTest(res);
  assert.equal(summary.emptyState, false);
  assert.match(summary.headline, /^1 skill active · 1 triggered · 2 always-on · 8 evaluated$/);

  const empty = normalizeSkillTriggerTestResponse(null, 'demo');
  assert.deepEqual(empty, {
    project_slug: 'demo',
    active_skills: [],
    evaluated_count: 0,
    triggered_count: 0,
    always_count: 0,
    embedding_mode: 'unknown',
    prompt_section: null,
  });
  const emptySummary = summarizeSkillTriggerTest(empty);
  assert.equal(emptySummary.emptyState, true);
  assert.match(emptySummary.headline, /No skills fired/);
});

test('formatCosineScore / formatEmbeddingModeLabel', () => {
  assert.equal(formatCosineScore(0.7412), 'cos 0.74');
  assert.equal(formatCosineScore(null), null);
  assert.equal(formatCosineScore(undefined), null);
  assert.equal(formatCosineScore(Number.NaN), null);
  assert.equal(formatEmbeddingModeLabel('cosine'), 'Hybrid (Cosine)');
  assert.match(formatEmbeddingModeLabel('hybrid'), /Hybrid/);
  assert.equal(formatEmbeddingModeLabel('deterministic_only'), 'Deterministic only');
  assert.equal(formatEmbeddingModeLabel('deterministic'), 'Deterministic only');
  assert.equal(formatEmbeddingModeLabel('custom'), 'custom');
});

// ---------------------------------------------------------------------------
// RBAC
// ---------------------------------------------------------------------------

test('canManageSkills / canCreateGlobalSkill are admin-only', () => {
  assert.equal(canManageSkills(ADMIN), true);
  assert.equal(canManageSkills(MEMBER), false);
  assert.equal(canManageSkills(null), false);
  assert.equal(canManageSkills(undefined), false);
  assert.equal(canCreateGlobalSkill(ADMIN), true);
  assert.equal(canCreateGlobalSkill(MEMBER), false);
  assert.equal(canTestSkillTriggers(MEMBER), true);
  assert.equal(canTestSkillTriggers(null), false);
});

test('canEditSkillContent / canDeleteSkill: admin AND not repo', () => {
  assert.equal(canEditSkillContent({ source: 'admin' }, ADMIN), true);
  assert.equal(canEditSkillContent({ source: 'hub_global' }, ADMIN), true);
  assert.equal(canEditSkillContent({ source: 'repo' }, ADMIN), false);
  assert.equal(canEditSkillContent({ source: 'admin' }, MEMBER), false);
  assert.equal(canEditSkillContent({ source: 'hub_global' }, null), false);
  assert.equal(canDeleteSkill({ source: 'repo' }, ADMIN), false);
  assert.equal(canDeleteSkill({ source: 'hub_global' }, ADMIN), true);
});

test('canToggleProjectSkillOverride: admin AND (hub_global or repo)', () => {
  assert.equal(canToggleProjectSkillOverride({ source: 'hub_global' }, ADMIN), true);
  assert.equal(canToggleProjectSkillOverride({ source: 'repo' }, ADMIN), true);
  assert.equal(canToggleProjectSkillOverride({ source: 'admin' }, ADMIN), false);
  assert.equal(canToggleProjectSkillOverride({ source: 'hub_global' }, MEMBER), false);
  assert.equal(canToggleProjectSkillOverride({ source: 'repo' }, undefined), false);
});
