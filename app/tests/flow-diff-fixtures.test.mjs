// Run from app/: node --test tests/flow-diff-fixtures.test.mjs  (Node 22.18+ strips TS directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  STEP_DIFF_STATUS_META,
  computeFixtureSuiteSummary,
  computeJsonDiffLines,
  filterStepDiffs,
  formatCostDelta,
  formatDurationCompact,
  formatDurationDelta,
  formatJsonScalar,
  formatPayloadPreview,
  formatRunShortId,
  formatRunStateLabel,
  formatTokensCompact,
  formatTokensDelta,
  formatUsdCompact,
  getDeltaTone,
  indexFixtureResultsById,
  summarizeJsonDiff,
  summarizeStepDiffCounts,
  summarizeTriggerPayload,
} from '../src/lib/flow-diff-helpers.ts';

test('formatDurationDelta formats positive, negative, zero, seconds, minutes, and non-finite inputs', () => {
  assert.equal(formatDurationDelta(0), '0ms');
  assert.equal(formatDurationDelta(null), '0ms');
  assert.equal(formatDurationDelta(undefined), '0ms');
  assert.equal(formatDurationDelta(Number.NaN), '0ms');
  assert.equal(formatDurationDelta(140), '+140ms');
  assert.equal(formatDurationDelta(-320), '-320ms');
  assert.equal(formatDurationDelta(1500), '+1.5s');
  assert.equal(formatDurationDelta(-2000), '-2s');
  assert.equal(formatDurationDelta(12450), '+12.5s');
  assert.equal(formatDurationDelta(65000), '+1m 5s');
  assert.equal(formatDurationDelta(-120000), '-2m');
});

test('formatTokensDelta and formatTokensCompact format small and k-scaled counts cleanly', () => {
  assert.equal(formatTokensDelta(0), '0 tok');
  assert.equal(formatTokensDelta(null), '0 tok');
  assert.equal(formatTokensDelta(420), '+420 tok');
  assert.equal(formatTokensDelta(-85), '-85 tok');
  assert.equal(formatTokensDelta(1500), '+1.5k tok');
  assert.equal(formatTokensDelta(-2000), '-2k tok');

  assert.equal(formatTokensCompact(0), '0 tok');
  assert.equal(formatTokensCompact(640), '640 tok');
  assert.equal(formatTokensCompact(1250), '1.3k tok');
});

test('formatCostDelta and formatUsdCompact handle cents, sub-cents, negative, and zero', () => {
  assert.equal(formatCostDelta(0), '$0.00');
  assert.equal(formatCostDelta(undefined), '$0.00');
  assert.equal(formatCostDelta(0.01), '+$0.01');
  assert.equal(formatCostDelta(-0.02), '-$0.02');
  assert.equal(formatCostDelta(1.25), '+$1.25');
  assert.equal(formatCostDelta(0.004), '+$0.004');
  assert.equal(formatCostDelta(-0.0002), '-<$0.001');

  assert.equal(formatUsdCompact(0), '$0.00');
  assert.equal(formatUsdCompact(0.004), '<$0.01');
  assert.equal(formatUsdCompact(0.14), '$0.14');
});

test('formatDurationCompact and getDeltaTone behave deterministically', () => {
  assert.equal(formatDurationCompact(0), '0ms');
  assert.equal(formatDurationCompact(840), '840ms');
  assert.equal(formatDurationCompact(1450), '1.45s');
  assert.equal(formatDurationCompact(90000), '1m 30s');

  assert.equal(getDeltaTone(0), 'neutral');
  assert.equal(getDeltaTone(-120), 'success');
  assert.equal(getDeltaTone(120), 'warning');
  assert.equal(getDeltaTone(120, { lowerIsBetter: false }), 'success');
  assert.equal(getDeltaTone(-120, { lowerIsBetter: false }), 'warning');
});

test('computeJsonDiffLines detects added, removed, changed, and unchanged nested keys deterministically', () => {
  const base = {
    verdict: 'changes_requested',
    metrics: { score: 0.72, retries: 1 },
    tags: ['lint', 'old'],
    removed_flag: true,
  };
  const target = {
    tags: ['lint', 'new', 'extra'],
    verdict: 'approved',
    metrics: { retries: 1, score: 0.94, latency_ms: 42 },
  };

  const lines = computeJsonDiffLines(base, target);
  const byPath = new Map(lines.map((l) => [l.path, l]));

  assert.deepEqual(byPath.get('verdict'), {
    path: 'verdict',
    kind: 'changed',
    baseValue: '"changes_requested"',
    targetValue: '"approved"',
  });
  assert.deepEqual(byPath.get('metrics.retries'), {
    path: 'metrics.retries',
    kind: 'unchanged',
    baseValue: '1',
    targetValue: '1',
  });
  assert.deepEqual(byPath.get('metrics.score'), {
    path: 'metrics.score',
    kind: 'changed',
    baseValue: '0.72',
    targetValue: '0.94',
  });
  assert.deepEqual(byPath.get('metrics.latency_ms'), {
    path: 'metrics.latency_ms',
    kind: 'added',
    targetValue: '42',
  });
  assert.deepEqual(byPath.get('removed_flag'), {
    path: 'removed_flag',
    kind: 'removed',
    baseValue: 'true',
  });
  assert.deepEqual(byPath.get('tags[0]'), {
    path: 'tags[0]',
    kind: 'unchanged',
    baseValue: '"lint"',
    targetValue: '"lint"',
  });
  assert.deepEqual(byPath.get('tags[1]'), {
    path: 'tags[1]',
    kind: 'changed',
    baseValue: '"old"',
    targetValue: '"new"',
  });
  assert.deepEqual(byPath.get('tags[2]'), {
    path: 'tags[2]',
    kind: 'added',
    targetValue: '"extra"',
  });

  const summary = summarizeJsonDiff(lines);
  assert.equal(summary.total, 8);
  assert.equal(summary.added, 2);
  assert.equal(summary.removed, 1);
  assert.equal(summary.changed, 3);
  assert.equal(summary.unchanged, 2);
  assert.equal(summary.hasChanges, true);
});

test('computeJsonDiffLines handles added/removed entire objects, primitives, and maxLines cap', () => {
  const addedOnly = computeJsonDiffLines(undefined, { a: 1, b: { c: 'ok' } });
  assert.deepEqual(addedOnly, [
    { path: 'a', kind: 'added', targetValue: '1' },
    { path: 'b.c', kind: 'added', targetValue: '"ok"' },
  ]);

  const removedOnly = computeJsonDiffLines({ x: [10, 20] }, undefined);
  assert.deepEqual(removedOnly, [
    { path: 'x[0]', kind: 'removed', baseValue: '10' },
    { path: 'x[1]', kind: 'removed', baseValue: '20' },
  ]);

  const typeMismatch = computeJsonDiffLines({ a: { nested: 1 } }, { a: 'plain' });
  assert.deepEqual(typeMismatch, [
    { path: 'a', kind: 'changed', baseValue: '{"nested":1}', targetValue: '"plain"' },
  ]);

  const capped = computeJsonDiffLines(
    { a: 1, b: 2, c: 3, d: 4 },
    { a: 10, b: 20, c: 30, d: 40 },
    { maxLines: 2 },
  );
  assert.equal(capped.length, 2);

  assert.equal(computeJsonDiffLines(undefined, undefined).length, 0);
  assert.equal(computeJsonDiffLines({}, {}).length, 0);
});

test('summarizeStepDiffCounts and filterStepDiffs classify all StepDiffStatus values', () => {
  const steps = [
    { step_id: 's1', block_id: 'git.diff', status: 'unchanged' },
    { step_id: 's2', block_id: 'agent.review', status: 'output_changed' },
    { step_id: 's3', block_id: 'dev.test', status: 'status_changed' },
    { step_id: 's4', block_id: 'logic.if_else', status: 'branch_diverged' },
    { step_id: 's5', block_id: 'bridge.post', status: 'added' },
    { step_id: 's6', block_id: 'bridge.dm', status: 'removed' },
  ];

  const counts = summarizeStepDiffCounts(steps);
  assert.equal(counts.total, 6);
  assert.equal(counts.unchanged, 1);
  assert.equal(counts.outputChanged, 1);
  assert.equal(counts.statusChanged, 1);
  assert.equal(counts.changed, 2);
  assert.equal(counts.diverged, 1);
  assert.equal(counts.added, 1);
  assert.equal(counts.removed, 1);
  assert.equal(counts.changedTotal, 5);

  assert.equal(filterStepDiffs(steps, false).length, 6);
  assert.deepEqual(
    filterStepDiffs(steps, true).map((s) => s.step_id),
    ['s2', 's3', 's4', 's5', 's6'],
  );

  // Ensure every status has human-readable metadata and zero runtime jargon.
  for (const meta of Object.values(STEP_DIFF_STATUS_META)) {
    assert.ok(meta.label.length > 0);
    assert.doesNotMatch(meta.label, /deterministic|hybrid|agentic/i);
  }
});

test('computeFixtureSuiteSummary and indexFixtureResultsById summarize pass/fail suites accurately', () => {
  assert.equal(computeFixtureSuiteSummary(null), null);

  const allPassSuite = {
    flow_id: 'flow-pr-review',
    total: 3,
    passed: 3,
    failed: 0,
    all_passed: true,
    cases: [
      {
        fixture_id: 'fix-1',
        fixture_name: 'Small PR',
        run_id: 'frun-101',
        passed: true,
        expected_status: 'simulated',
        actual_status: 'simulated',
        duration_ms: 120,
      },
      {
        fixture_id: 'fix-2',
        fixture_name: 'Docs PR',
        run_id: 'frun-102',
        passed: true,
        expected_status: 'simulated',
        actual_status: 'simulated',
        duration_ms: 80,
      },
      {
        fixture_id: 'fix-3',
        fixture_name: 'Draft PR',
        run_id: 'frun-103',
        passed: true,
        expected_status: 'simulated',
        actual_status: 'simulated',
        duration_ms: 50,
      },
    ],
  };

  const passSummary = computeFixtureSuiteSummary(allPassSuite);
  assert.ok(passSummary);
  assert.equal(passSummary.passed, 3);
  assert.equal(passSummary.total, 3);
  assert.equal(passSummary.failed, 0);
  assert.equal(passSummary.allPassed, true);
  assert.equal(passSummary.passRate, 1);
  assert.equal(passSummary.passRateLabel, '100%');
  assert.equal(passSummary.bannerLabel, '3/3 passed');
  assert.equal(passSummary.tone, 'success');
  assert.equal(passSummary.totalDurationMs, 250);

  const mixedSuite = {
    flow_id: 'flow-pr-review',
    draft_id: 'fdraft-9',
    total: 3,
    passed: 2,
    failed: 1,
    all_passed: false,
    cases: [
      {
        fixture_id: 'fix-1',
        fixture_name: 'Small PR',
        run_id: 'frun-201',
        passed: true,
        actual_status: 'simulated',
        duration_ms: 110,
      },
      {
        fixture_id: 'fix-2',
        fixture_name: 'Broken Cargo PR',
        run_id: 'frun-202',
        passed: false,
        expected_status: 'simulated',
        actual_status: 'failed',
        duration_ms: 490,
        failed_step_id: 'run_tests',
        error_message: 'cargo test exited 101',
      },
      {
        fixture_id: 'fix-3',
        fixture_name: 'Release PR',
        run_id: 'frun-203',
        passed: true,
        actual_status: 'simulated',
        duration_ms: 100,
      },
    ],
  };

  const failSummary = computeFixtureSuiteSummary(mixedSuite);
  assert.ok(failSummary);
  assert.equal(failSummary.allPassed, false);
  assert.equal(failSummary.passRateLabel, '67%');
  assert.equal(failSummary.bannerLabel, '1 failed · 2/3 passed');
  assert.equal(failSummary.tone, 'danger');
  assert.equal(failSummary.totalDurationMs, 700);

  const indexed = indexFixtureResultsById(mixedSuite);
  assert.equal(indexed['fix-2']?.failed_step_id, 'run_tests');
  assert.equal(indexed['fix-1']?.run_id, 'frun-201');
  assert.equal(indexed['missing'], undefined);
});

test('summarizeTriggerPayload, formatPayloadPreview, formatRunShortId, formatJsonScalar, and formatRunStateLabel', () => {
  assert.equal(summarizeTriggerPayload(null), 'Empty trigger payload');
  assert.equal(summarizeTriggerPayload({}), 'Empty trigger payload');
  assert.equal(
    summarizeTriggerPayload({
      pr: { number: 42, head_branch: 'feat/flows-diff' },
      action: 'opened',
    }),
    'PR #42 · feat/flows-diff · opened',
  );
  assert.equal(
    summarizeTriggerPayload({ channel: 'releases', message: 'v2.4' }),
    '#releases',
  );
  assert.equal(
    summarizeTriggerPayload({ foo: 1, bar: 2, baz: 3, qux: 4 }),
    '4 fields: foo, bar, baz +1',
  );

  assert.equal(formatRunShortId('frun-short'), 'frun-short');
  assert.equal(formatRunShortId('frun-0123456789abcdefghijk', 14), 'frun-01234567…');
  assert.equal(formatRunShortId(null), '—');

  assert.equal(formatJsonScalar('hello'), '"hello"');
  assert.equal(formatJsonScalar(null), 'null');
  assert.equal(formatJsonScalar(false), 'false');
  assert.ok(formatPayloadPreview({ a: 1 }).includes('"a": 1'));
  assert.ok(formatPayloadPreview({ big: 'x'.repeat(200) }, 40).includes('truncated'));

  assert.equal(formatRunStateLabel('succeeded'), 'Succeeded');
  assert.equal(formatRunStateLabel('waiting_approval'), 'Waiting Approval');
  assert.equal(formatRunStateLabel(null), 'Unknown');
});
