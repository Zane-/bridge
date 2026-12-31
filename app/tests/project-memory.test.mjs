// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  allowedRecallModesForRole,
  buildMemoryDraftFromMessage,
  buildQuickRecallSwitchPatch,
  canApprovePinnedMemory,
  canDeleteMemory,
  canEditMemory,
  canImportMemories,
  canManageMemorySettings,
  canPinMemory,
  canSwitchMemoryRecall,
  canWriteMemories,
  classifyMemoryImportOutcome,
  collectMemoryFacets,
  computePinnedBudgetMetrics,
  createEmptyMemoryDraft,
  filterAndSortMemories,
  formatEmbeddingStatusDisplay,
  formatMemoryConfidenceMeta,
  formatMemoryKindLabel,
  formatMemorySourceMeta,
  formatMemorySummaryLine,
  formatRecallModeMeta,
  formatRecallTelemetry,
  formatSimilarityPercent,
  isRepoManagedMemory,
  isUnsupportedMemoriesError,
  MEMORY_RECALL_MODES,
  memoryToDraft,
  normalizeConceptList,
  normalizeExportFiles,
  normalizeMemoryKindInput,
  normalizeMemoryRecallResponse,
  normalizeProjectMemoriesResponse,
  normalizeRunMemoriesResponse,
  normalizeTriggerList,
  parseMemoryMarkdown,
  renderMemoryMarkdown,
  resolveMemoryProjectSlug,
  slugifyMemoryText,
  summarizeRunMemories,
} from '../src/lib/project-memory.ts';

function makeMemory(overrides = {}) {
  return {
    id: 'mem-1',
    project_slug: 'alpha',
    slug: 'isolate-release-builds',
    title: 'Isolate release build outputs',
    body: 'Always direct release builds to a dedicated output directory so debug artifacts never mix.',
    recall: 'pinned',
    kind: 'workflow',
    concepts: ['builds', 'release'],
    triggers: ['release', 'derived-data'],
    scope: { agents: [], modes: [] },
    priority: 80,
    source: 'human',
    repo_path: null,
    author_id: 'owner',
    confidence: 'confirmed',
    links: [],
    meta: {},
    content_hash: 'sha256:abc',
    recall_count: 12,
    last_recalled_at: '2026-12-30T10:00:00Z',
    embedded: true,
    created_at: '2026-12-29T10:00:00Z',
    updated_at: '2026-12-30T10:00:00Z',
    ...overrides,
  };
}

test('formatRecallModeMeta, source, confidence, and kind labels cover all modes and custom kinds', () => {
  assert.deepEqual(MEMORY_RECALL_MODES, ['pinned', 'ambient', 'indexed', 'hidden']);

  assert.equal(formatRecallModeMeta('pinned').label, 'Pinned');
  assert.equal(formatRecallModeMeta('pinned').tone, 'accent');
  assert.equal(formatRecallModeMeta('pinned').icon, 'pin');

  assert.equal(formatRecallModeMeta('ambient').label, 'Ambient');
  assert.equal(formatRecallModeMeta('ambient').tone, 'success');
  assert.equal(formatRecallModeMeta('ambient').icon, 'sparkles');

  assert.equal(formatRecallModeMeta('indexed').label, 'Indexed');
  assert.equal(formatRecallModeMeta('indexed').tone, 'neutral');

  assert.equal(formatRecallModeMeta('hidden').label, 'Hidden');
  assert.equal(formatRecallModeMeta('hidden').tone, 'muted');

  // Unknown fallback defaults safely to ambient metadata.
  assert.equal(formatRecallModeMeta('future_mode').mode, 'ambient');

  assert.equal(formatMemorySourceMeta('human').label, 'Human');
  assert.equal(formatMemorySourceMeta('agent').label, 'Agent');
  assert.equal(formatMemorySourceMeta('repo').label, 'Repo');
  assert.equal(formatMemorySourceMeta('import').label, 'Import');

  assert.equal(formatMemoryConfidenceMeta('confirmed').tone, 'success');
  assert.equal(formatMemoryConfidenceMeta('inferred').tone, 'neutral');
  assert.equal(formatMemoryConfidenceMeta('needs_review').tone, 'warning');
  assert.equal(formatMemoryConfidenceMeta('needs_review').label, 'Needs review');

  assert.equal(formatMemoryKindLabel('preference'), 'Preference');
  assert.equal(formatMemoryKindLabel('decision'), 'Decision');
  assert.equal(formatMemoryKindLabel('architecture'), 'Architecture');
  assert.equal(formatMemoryKindLabel('gotcha'), 'Gotcha');
  assert.equal(formatMemoryKindLabel('custom:release-runbook'), 'Release Runbook');
  assert.equal(formatMemoryKindLabel(''), 'Note');

  assert.equal(normalizeMemoryKindInput('Gotcha'), 'gotcha');
  assert.equal(normalizeMemoryKindInput('Release Notes!'), 'custom:release-notes');
  assert.equal(normalizeMemoryKindInput('custom:API Contract'), 'custom:api-contract');
  assert.equal(slugifyMemoryText('Always Isolate Release Outputs!'), 'always-isolate-release-outputs');
});

test('filterAndSortMemories and collectMemoryFacets filter by mode, needs_review, kind, concept, and query', () => {
  const m1 = makeMemory({
    id: 'm1',
    slug: 'alpha-pinned',
    title: 'Never bypass pre-push hooks',
    recall: 'pinned',
    kind: 'workflow',
    concepts: ['git', 'ci'],
    priority: 70,
    updated_at: '2026-12-30T09:00:00Z',
  });
  const m2 = makeMemory({
    id: 'm2',
    slug: 'beta-review',
    title: 'Agent proposed migration lock rule',
    recall: 'ambient',
    kind: 'gotcha',
    concepts: ['database', 'migrations'],
    triggers: ['sqlite', 'pragma'],
    confidence: 'needs_review',
    priority: 90,
    updated_at: '2026-12-30T11:00:00Z',
  });
  const m3 = makeMemory({
    id: 'm3',
    slug: 'gamma-indexed',
    title: 'Legacy schema glossary',
    recall: 'indexed',
    kind: 'glossary',
    concepts: ['database'],
    priority: 40,
    updated_at: '2026-12-28T09:00:00Z',
  });
  const m4 = makeMemory({
    id: 'm4',
    slug: 'delta-hidden',
    title: 'Superseded endpoint note',
    recall: 'hidden',
    kind: 'decision',
    concepts: ['api'],
    priority: 50,
    updated_at: '2026-12-27T09:00:00Z',
  });

  const all = [m4, m3, m1, m2];
  // Needs-review items float to the top, followed by recall tier (pinned -> ambient -> indexed -> hidden).
  assert.deepEqual(
    filterAndSortMemories(all).map((m) => m.id),
    ['m2', 'm1', 'm3', 'm4'],
  );

  assert.deepEqual(
    filterAndSortMemories(all, { mode: 'needs_review' }).map((m) => m.id),
    ['m2'],
  );
  assert.deepEqual(
    filterAndSortMemories(all, { mode: 'pinned' }).map((m) => m.id),
    ['m1'],
  );
  assert.deepEqual(
    filterAndSortMemories(all, { kind: 'gotcha' }).map((m) => m.id),
    ['m2'],
  );
  assert.deepEqual(
    filterAndSortMemories(all, { concept: 'database' }).map((m) => m.id),
    ['m2', 'm3'],
  );
  // Query matches triggers and body as well as title.
  assert.deepEqual(
    filterAndSortMemories(all, { query: 'pragma' }).map((m) => m.id),
    ['m2'],
  );
  assert.deepEqual(
    filterAndSortMemories(all, { query: 'pre-push' }).map((m) => m.id),
    ['m1'],
  );

  const facets = collectMemoryFacets(all);
  assert.equal(facets.modes.all, 4);
  assert.equal(facets.modes.pinned, 1);
  assert.equal(facets.modes.ambient, 1);
  assert.equal(facets.modes.indexed, 1);
  assert.equal(facets.modes.hidden, 1);
  assert.equal(facets.modes.needs_review, 1);
  assert.equal(facets.concepts[0]?.id, 'database');
  assert.equal(facets.concepts[0]?.count, 2);
});

test('Markdown + YAML renderMemoryMarkdown and parseMemoryMarkdown round-trip cleanly', () => {
  const original = createEmptyMemoryDraft({
    slug: 'api-contract-compat',
    title: 'API contract: keep optional fields backward-compatible',
    body: 'Always treat missing JSON fields gracefully on older hubs.\n\n- Never throw on 404.\n- Normalize counts.',
    recall: 'pinned',
    kind: 'architecture',
    concepts: ['api', 'backward-compat', 'rest'],
    triggers: ['api.ts', 'serde'],
    scope: { agents: ['builder-a', 'reviewer-b'], modes: ['build', 'review'] },
    priority: 92,
    confidence: 'confirmed',
    links: [
      { rel: 'supersedes', target: 'old-api-note' },
      { rel: 'evidence', target: 'pr-120' },
    ],
    meta: { source_channel: 'architecture', source_seq: 42 },
  });

  const md = renderMemoryMarkdown(original);
  assert.match(md, /^---\nschema: bridge-memory\/v1\n/);
  assert.match(md, /title: "API contract: keep optional fields backward-compatible"/);
  assert.match(md, /recall: pinned/);
  assert.match(md, /priority: 92/);
  assert.match(md, /agents: \[builder-a, reviewer-b\]/);
  assert.match(md, /modes: \[build, review\]/);
  assert.match(md, /rel: supersedes/);

  const parsed = parseMemoryMarkdown(md);
  assert.equal(parsed.error, null);
  assert.deepEqual(parsed.warnings, []);
  assert.equal(parsed.draft.slug, original.slug);
  assert.equal(parsed.draft.title, original.title);
  assert.equal(parsed.draft.body, original.body);
  assert.equal(parsed.draft.recall, original.recall);
  assert.equal(parsed.draft.kind, original.kind);
  assert.deepEqual(parsed.draft.concepts, original.concepts);
  assert.deepEqual(parsed.draft.triggers, original.triggers);
  assert.deepEqual(parsed.draft.scope, original.scope);
  assert.equal(parsed.draft.priority, original.priority);
  assert.deepEqual(parsed.draft.links, original.links);
  assert.deepEqual(parsed.draft.meta, original.meta);

  // Deleting concepts in raw YAML must not resurrect stale fallback concepts.
  const withoutConcepts = md.replace(/^concepts:.*\n/m, '');
  const reparsed = parseMemoryMarkdown(withoutConcepts, original);
  assert.equal(reparsed.error, null);
  assert.deepEqual(reparsed.draft.concepts, []);

  // Unclosed YAML frontmatter returns a clear error.
  const broken = parseMemoryMarkdown('---\ntitle: Broken\nrecall: ambient\nNo closing fence');
  assert.ok(broken.error && broken.error.includes('Unclosed YAML frontmatter'));

  // Block-style YAML lists and inline link objects also parse cleanly.
  const blockYaml = [
    '---',
    'title: Block list test',
    'recall: indexed',
    'kind: custom:ops-guide',
    'concepts:',
    '  - deploy',
    '  - ops',
    'scope:',
    '  agents:',
    '    - "@ops-bot"',
    '  modes:',
    '    - health_check',
    'links:',
    '  - { rel: relates_to, target: release-checklist }',
    '---',
    '',
    'Run health checks before switching traffic.',
  ].join('\n');
  const parsedBlock = parseMemoryMarkdown(blockYaml);
  assert.equal(parsedBlock.error, null);
  assert.equal(parsedBlock.draft.kind, 'custom:ops-guide');
  assert.deepEqual(parsedBlock.draft.concepts, ['deploy', 'ops']);
  assert.deepEqual(parsedBlock.draft.scope, { agents: ['ops-bot'], modes: ['health_check'] });
  assert.deepEqual(parsedBlock.draft.links, [
    { rel: 'relates_to', target: 'release-checklist' },
  ]);
});

test('buildMemoryDraftFromMessage extracts clean title, defaults to ambient, and keeps provenance', () => {
  const draft = buildMemoryDraftFromMessage({
    body: '> **Someone:** quoted noise\n\n### Always run migrations inside a transaction\nKeep schema upgrades atomic across restarts.',
    authorId: 'alice',
    channel: 'general',
    seq: 88,
  });

  assert.equal(draft.title, 'Always run migrations inside a transaction');
  assert.equal(draft.slug, 'always-run-migrations-inside-a-transaction');
  assert.equal(draft.recall, 'ambient');
  assert.equal(draft.meta.source_channel, 'general');
  assert.equal(draft.meta.source_seq, 88);
  assert.equal(draft.meta.source_author, 'alice');

  const copyDraft = memoryToDraft(makeMemory());
  assert.equal(copyDraft.title, 'Isolate release build outputs');
  assert.deepEqual(normalizeConceptList([' Build ', 'build', 'CI/CD', '']), ['build', 'ci/cd']);
  assert.deepEqual(normalizeTriggerList(['SQLite', 'sqlite', '  FTS5 ']), ['SQLite', 'FTS5']);
});

test('computePinnedBudgetMetrics, embedding health, summary line, and telemetry format accurately', () => {
  const ok = computePinnedBudgetMetrics(1200, 4000);
  assert.equal(ok.level, 'ok');
  assert.equal(ok.percent, 30);
  assert.equal(ok.overflowChars, 0);

  const warn = computePinnedBudgetMetrics(3400, 4000);
  assert.equal(warn.level, 'warning');
  assert.equal(warn.percent, 85);
  assert.equal(warn.overflowChars, 0);

  const overflow = computePinnedBudgetMetrics(4650, 4000);
  assert.equal(overflow.level, 'overflow');
  assert.equal(overflow.overflowChars, 650);
  assert.match(overflow.label, /\+650 over/);

  assert.equal(
    formatMemorySummaryLine({ pinned: 4, ambient: 18, indexed: 0, hidden: 2, needs_review: 1 }),
    '4 pinned · 18 ambient',
  );
  assert.equal(
    formatMemorySummaryLine({ pinned: 2, ambient: 5, indexed: 3, hidden: 0, needs_review: 0 }),
    '2 pinned · 5 ambient · 3 indexed',
  );
  assert.equal(
    formatMemorySummaryLine({ pinned: 0, ambient: 0, indexed: 0, hidden: 0, needs_review: 0 }),
    'No memories yet — save rules, gotchas, and decisions',
  );

  const hybridOk = formatEmbeddingStatusDisplay({
    provider: 'ollama',
    model: 'nomic-embed-text',
    available: true,
    embedded_count: 34,
    total_embeddable: 34,
    mode: 'hybrid',
  });
  assert.equal(hybridOk.label, 'Ollama · nomic-embed-text · 34/34');
  assert.equal(hybridOk.tone, 'success');
  assert.equal(hybridOk.needsReindex, false);

  const hybridPartial = formatEmbeddingStatusDisplay({
    provider: 'ollama',
    model: 'nomic-embed-text',
    available: true,
    embedded_count: 10,
    total_embeddable: 34,
    mode: 'hybrid',
  });
  assert.equal(hybridPartial.tone, 'accent');
  assert.equal(hybridPartial.needsReindex, true);

  const fallback = formatEmbeddingStatusDisplay({
    provider: 'ollama',
    model: 'nomic-embed-text',
    available: false,
    embedded_count: 0,
    total_embeddable: 12,
    mode: 'lexical_fallback',
  });
  assert.equal(fallback.label, 'Lexical fallback');
  assert.equal(fallback.tone, 'warning');
  assert.equal(fallback.isHybrid, false);

  assert.equal(formatSimilarityPercent(0.842), '84%');
  assert.equal(formatSimilarityPercent(3500, true), '35%');
  assert.equal(formatRecallTelemetry(0, null), 'Not recalled yet');
  assert.equal(
    formatRecallTelemetry(12, '2026-12-30T10:00:00Z', () => '2h ago'),
    'Recalled 12× · 2h ago',
  );
});

test('RBAC helpers strictly gate pinning, pin approvals, and memory settings to admin', () => {
  assert.equal(canPinMemory('admin'), true);
  assert.equal(canPinMemory('agent'), false);
  assert.equal(canPinMemory('read_only'), false);
  assert.equal(canPinMemory(null), false);

  assert.equal(canApprovePinnedMemory('admin'), true);
  assert.equal(canApprovePinnedMemory('agent'), false);

  assert.equal(canManageMemorySettings('admin'), true);
  assert.equal(canManageMemorySettings('agent'), false);
  assert.equal(canManageMemorySettings('read_only'), false);

  assert.equal(canImportMemories('admin'), true);
  assert.equal(canImportMemories('agent'), false);
  assert.equal(canImportMemories('read_only'), false);
  assert.equal(canImportMemories(null), false);

  assert.equal(canWriteMemories('admin'), true);
  assert.equal(canWriteMemories('agent'), true);
  assert.equal(canWriteMemories('read_only'), false);
  assert.equal(canWriteMemories(undefined), false);

  assert.deepEqual(allowedRecallModesForRole('admin'), ['pinned', 'ambient', 'indexed', 'hidden']);
  assert.deepEqual(allowedRecallModesForRole('agent'), ['ambient', 'indexed', 'hidden']);
  assert.deepEqual(allowedRecallModesForRole('agent', 'pinned'), [
    'pinned',
    'ambient',
    'indexed',
    'hidden',
  ]);
});

test('RBAC helpers align delete, edit, repo override, and 1-tap recall switch with server rules', () => {
  const admin = { role: 'admin', agent_id: 'owner' };
  const alice = { role: 'agent', agent_id: 'Alice' };
  const bob = { role: 'agent', agent_id: 'bob' };
  const blankAgent = { role: 'agent', agent_id: '   ' };
  const viewer = { role: 'read_only', agent_id: 'alice' };

  const aliceAmbient = makeMemory({
    id: 'mem-alice-ambient',
    source: 'human',
    recall: 'ambient',
    author_id: '  alice ',
  });
  const alicePinned = makeMemory({
    id: 'mem-alice-pinned',
    source: 'human',
    recall: 'pinned',
    author_id: 'alice',
  });
  const bobAmbient = makeMemory({
    id: 'mem-bob-ambient',
    source: 'agent',
    recall: 'ambient',
    author_id: 'bob',
  });
  const blankAuthorAmbient = makeMemory({
    id: 'mem-blank-author',
    source: 'human',
    recall: 'ambient',
    author_id: '',
  });
  const repoMemBySource = makeMemory({
    id: 'repo:alpha:rules',
    source: 'repo',
    recall: 'ambient',
    author_id: 'alice',
    repo_path: '.bridge/memory/rules.md',
  });
  const repoMemByPrefix = makeMemory({
    id: 'repo:alpha:legacy',
    source: 'human',
    recall: 'ambient',
    author_id: 'alice',
  });

  assert.equal(isRepoManagedMemory(repoMemBySource), true);
  assert.equal(isRepoManagedMemory(repoMemByPrefix), true);
  assert.equal(isRepoManagedMemory(aliceAmbient), false);
  assert.equal(isRepoManagedMemory(null), false);

  // Delete is strictly admin-only and rejects repo memories and unsaved drafts.
  assert.equal(canDeleteMemory('admin', aliceAmbient), true);
  assert.equal(canDeleteMemory('admin', alicePinned), true);
  assert.equal(canDeleteMemory('admin', repoMemBySource), false);
  assert.equal(canDeleteMemory('admin', repoMemByPrefix), false);
  assert.equal(canDeleteMemory('admin', null), false);
  assert.equal(canDeleteMemory('admin'), true);
  assert.equal(canDeleteMemory('agent', aliceAmbient), false);
  assert.equal(canDeleteMemory('read_only', aliceAmbient), false);
  assert.equal(canDeleteMemory(null, aliceAmbient), false);

  // Creating new Hub memories (memory == null) is allowed for admin + agent, blocked for viewer/null.
  assert.equal(canEditMemory(admin, null), true);
  assert.equal(canEditMemory(alice, null), true);
  assert.equal(canEditMemory(viewer, null), false);
  assert.equal(canEditMemory(null, null), false);

  // Admin can edit & recall-switch any memory, including pinned, other authors, and repo overrides.
  for (const mem of [aliceAmbient, alicePinned, bobAmbient, repoMemBySource, repoMemByPrefix]) {
    assert.equal(canEditMemory(admin, mem), true, `admin should edit ${mem.id}`);
    assert.equal(canSwitchMemoryRecall(admin, mem), true, `admin should switch ${mem.id}`);
    assert.equal(canSwitchMemoryRecall(admin, mem, 'pinned'), true, `admin should pin ${mem.id}`);
  }

  // Non-admin contributor can edit & recall-switch ONLY own non-pinned Hub memories (and never pin).
  assert.equal(canEditMemory(alice, aliceAmbient), true);
  assert.equal(canSwitchMemoryRecall(alice, aliceAmbient), true);
  assert.equal(canSwitchMemoryRecall(alice, aliceAmbient, 'indexed'), true);
  assert.equal(canSwitchMemoryRecall(alice, aliceAmbient, 'hidden'), true);
  assert.equal(canSwitchMemoryRecall(alice, aliceAmbient, 'pinned'), false);

  assert.equal(canEditMemory(alice, alicePinned), false);
  assert.equal(canSwitchMemoryRecall(alice, alicePinned), false);
  assert.equal(canSwitchMemoryRecall(alice, alicePinned, 'ambient'), false);

  assert.equal(canEditMemory(alice, bobAmbient), false);
  assert.equal(canSwitchMemoryRecall(alice, bobAmbient), false);
  assert.equal(canEditMemory(bob, aliceAmbient), false);

  assert.equal(canEditMemory(alice, repoMemBySource), false);
  assert.equal(canSwitchMemoryRecall(alice, repoMemBySource), false);
  assert.equal(canEditMemory(alice, repoMemByPrefix), false);
  assert.equal(canSwitchMemoryRecall(alice, repoMemByPrefix), false);

  // Blank agent_id must never match blank author_id.
  assert.equal(canEditMemory(blankAgent, blankAuthorAmbient), false);
  assert.equal(canSwitchMemoryRecall(blankAgent, blankAuthorAmbient), false);

  // Read-only accounts cannot edit or switch recall even when agent_id matches author_id.
  assert.equal(canEditMemory(viewer, aliceAmbient), false);
  assert.equal(canSwitchMemoryRecall(viewer, aliceAmbient), false);
});

test('buildQuickRecallSwitchPatch promotes needs_review items for admins and stays minimal otherwise', () => {
  const staged = makeMemory({
    id: 'mem-staged',
    source: 'agent',
    recall: 'hidden',
    confidence: 'needs_review',
  });
  const confirmed = makeMemory({
    id: 'mem-confirmed',
    source: 'human',
    recall: 'ambient',
    confidence: 'confirmed',
  });
  const repoMem = makeMemory({
    id: 'repo:alpha:rule',
    source: 'repo',
    recall: 'ambient',
    confidence: 'needs_review',
  });

  assert.deepEqual(buildQuickRecallSwitchPatch(staged, 'ambient', true), {
    recall: 'ambient',
    confidence: 'confirmed',
  });
  assert.deepEqual(buildQuickRecallSwitchPatch(staged, 'indexed', true), {
    recall: 'indexed',
    confidence: 'confirmed',
  });
  assert.deepEqual(buildQuickRecallSwitchPatch(staged, 'hidden', true), {
    recall: 'hidden',
    confidence: 'confirmed',
  });
  assert.deepEqual(buildQuickRecallSwitchPatch(staged, 'pinned', true), {
    recall: 'pinned',
    approve_pin: true,
    confidence: 'confirmed',
  });

  // Non-admin callers, already-confirmed items, and repo overrides only send `{ recall }`.
  assert.deepEqual(buildQuickRecallSwitchPatch(staged, 'ambient', false), { recall: 'ambient' });
  assert.deepEqual(buildQuickRecallSwitchPatch(confirmed, 'pinned', true), { recall: 'pinned' });
  assert.deepEqual(buildQuickRecallSwitchPatch(repoMem, 'pinned', true), { recall: 'pinned' });
});

test('classifyMemoryImportOutcome surfaces per-file errors, preserves inputs on failure, and distinguishes partial imports', () => {
  const allFailed = classifyMemoryImportOutcome({
    created: 0,
    updated: 0,
    skipped: 0,
    errors: ['bad.md: missing title', 'broken.md: unclosed YAML frontmatter'],
  });
  assert.equal(allFailed.status, 'failed');
  assert.equal(allFailed.toastTone, 'danger');
  assert.equal(allFailed.clearInputs, false);
  assert.equal(allFailed.shouldRefresh, false);
  assert.equal(allFailed.summary, null);
  assert.equal(allFailed.errorText, 'bad.md: missing title\nbroken.md: unclosed YAML frontmatter');
  assert.match(allFailed.toastMessage, /2 errors/);

  const partial = classifyMemoryImportOutcome({
    created: 1,
    updated: 1,
    skipped: 0,
    errors: ['bad.md: invalid recall mode'],
  });
  assert.equal(partial.status, 'partial');
  assert.equal(partial.toastTone, 'warning');
  assert.equal(partial.clearInputs, false);
  assert.equal(partial.shouldRefresh, true);
  assert.equal(partial.errorText, 'bad.md: invalid recall mode');
  assert.match(partial.toastMessage, /Partial import/);
  assert.match(partial.toastMessage, /1 error/);

  const skippedOnly = classifyMemoryImportOutcome({
    created: 0,
    updated: 0,
    skipped: 2,
    errors: [],
  });
  assert.equal(skippedOnly.status, 'skipped');
  assert.equal(skippedOnly.toastTone, 'info');
  assert.equal(skippedOnly.clearInputs, false);
  assert.equal(skippedOnly.shouldRefresh, false);
  assert.equal(skippedOnly.errorText, null);

  const cleanSuccess = classifyMemoryImportOutcome({
    created: 2,
    updated: 1,
    skipped: 1,
    errors: [],
  });
  assert.equal(cleanSuccess.status, 'success');
  assert.equal(cleanSuccess.toastTone, 'success');
  assert.equal(cleanSuccess.clearInputs, true);
  assert.equal(cleanSuccess.shouldRefresh, true);
  assert.equal(cleanSuccess.errorText, null);
  assert.equal(cleanSuccess.summary, 'Imported 2 · updated 1 · skipped 1');
});

test('resolveMemoryProjectSlug picks the first non-empty trimmed slug and rejects blank fallbacks', () => {
  assert.equal(resolveMemoryProjectSlug('msg-proj', 'thread-proj', 'active-proj'), 'msg-proj');
  assert.equal(resolveMemoryProjectSlug('  ', 'thread-proj', 'active-proj'), 'thread-proj');
  assert.equal(resolveMemoryProjectSlug(null, undefined, '  active-proj  '), 'active-proj');
  assert.equal(resolveMemoryProjectSlug('', '   ', null, undefined), '');
});

test('normalizers and 404/older-hub guards handle partial, null, and nested payloads safely', () => {
  const empty = normalizeProjectMemoriesResponse(null, 'alpha');
  assert.equal(empty.project_slug, 'alpha');
  assert.equal(empty.settings.pinned_char_budget, 4000);
  assert.equal(empty.settings.require_pin_approval, true);
  assert.equal(empty.settings.mirror_to_disk, false);
  assert.deepEqual(empty.memories, []);

  const recall = normalizeMemoryRecallResponse(
    {
      pinned: [makeMemory({ id: 'p1', recall: 'pinned' })],
      ambient: [
        {
          memory: makeMemory({ id: 'a1', recall: 'ambient' }),
          score: 0.79,
          vector_score: 0.81,
          lexical_score: 0.65,
          trigger_boost: 0.1,
          reason: 'hybrid match',
        },
        { memory: null, score: 0.5 },
      ],
      prompt_section: '[PINNED MEMORIES]\n...',
    },
    'alpha',
  );
  assert.equal(recall.pinned.length, 1);
  assert.equal(recall.ambient.length, 1);
  assert.equal(recall.ambient[0]?.vector_score, 0.81);

  const runLog = normalizeRunMemoriesResponse({
    memories: [
      {
        id: 1,
        project_slug: 'alpha',
        memory_id: 'm1',
        memory_title: 'Rule A',
        memory_slug: 'rule-a',
        recall_mode: 'pinned',
        score: null,
        reason: 'pinned rule',
      },
      {
        id: 2,
        project_slug: 'alpha',
        memory_id: 'm1',
        memory_title: 'Rule A',
        memory_slug: 'rule-a',
        recall_mode: 'pinned',
        score: null,
        reason: 'duplicate ignored in summary',
      },
      {
        id: 3,
        project_slug: 'alpha',
        memory_id: 'm2',
        memory_title: 'Migration tip',
        memory_slug: 'migration-tip',
        recall_mode: 'ambient',
        score: 0.88,
        reason: 'cosine + BM25',
      },
    ],
  });
  assert.equal(runLog.length, 3);
  const summary = summarizeRunMemories(runLog);
  assert.equal(summary.pinned.length, 1);
  assert.equal(summary.ambient.length, 1);
  assert.equal(summary.total, 2);

  const canonicalExport = normalizeExportFiles({
    files: [{ path: 'build-rules.md', content: '---\ntitle: Build\n---' }],
  });
  assert.equal(canonicalExport.length, 1);
  assert.equal(canonicalExport[0]?.path, 'build-rules.md');
  assert.equal(normalizeExportFiles({ files: [{ filename: 'a.md', markdown: '# Hi' }] }).length, 1);
  assert.equal(normalizeExportFiles('---\ntitle: raw\n---').length, 1);

  assert.equal(isUnsupportedMemoriesError({ status: 404 }), true);
  assert.equal(isUnsupportedMemoriesError({ status: 501 }), true);
  assert.equal(isUnsupportedMemoriesError({ status: 500 }), false);
});

test('API client, store SSE, Settings views, Chat overflow, and LiveRunCard wire Project Memory cleanly', () => {
  const apiSrc = readFileSync(new URL('../src/lib/api.ts', import.meta.url), 'utf8');
  for (const method of [
    'listProjectMemories:',
    'createProjectMemory:',
    'updateProjectMemory:',
    'deleteProjectMemory:',
    'updateProjectMemorySettings:',
    'testProjectMemoryRecall:',
    'reindexProjectMemories:',
    'exportProjectMemories:',
    'importProjectMemories:',
    'listRunMemories:',
  ]) {
    assert.ok(apiSrc.includes(method), `api.ts missing ${method}`);
  }

  const storeSrc = readFileSync(new URL('../src/state/bridge-store.tsx', import.meta.url), 'utf8');
  assert.match(storeSrc, /case 'memory_updated':/);
  assert.match(storeSrc, /case 'memory_deleted':/);
  assert.match(storeSrc, /memoryRevision/);

  const detailSrc = readFileSync(
    new URL('../src/components/settings/project-detail-view.tsx', import.meta.url),
    'utf8',
  );
  assert.match(detailSrc, /title="Memory"/);
  assert.match(detailSrc, /to review/);
  assert.match(detailSrc, /onOpenMemory/);

  const hubSrc = readFileSync(new URL('../src/screens/hub-screen.tsx', import.meta.url), 'utf8');
  assert.match(hubSrc, /ProjectMemoryView/);
  assert.match(hubSrc, /case 'memory':/);

  const msgActionsSrc = readFileSync(
    new URL('../src/components/message-actions.tsx', import.meta.url),
    'utf8',
  );
  assert.match(msgActionsSrc, /Save as Memory…/);
  assert.match(msgActionsSrc, /onSaveAsMemory/);

  const chatSrc = readFileSync(new URL('../src/screens/chat-screen.tsx', import.meta.url), 'utf8');
  assert.match(chatSrc, /MemoryEditorModal/);
  assert.match(chatSrc, /onSaveAsMemory=/);

  const threadSrc = readFileSync(
    new URL('../src/screens/thread-detail-screen.tsx', import.meta.url),
    'utf8',
  );
  assert.match(threadSrc, /MemoryEditorModal/);
  assert.match(threadSrc, /onSaveAsMemory=/);

  const runCardSrc = readFileSync(
    new URL('../src/components/live-run-card.tsx', import.meta.url),
    'utf8',
  );
  assert.match(runCardSrc, /Memories used/);
  assert.match(runCardSrc, /listRunMemories/);
});
