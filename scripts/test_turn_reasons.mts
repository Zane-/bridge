import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';

import type { TurnReason, TurnReasonStats } from '../app/src/types/bridge.ts';

// Resolve the app's `@/` path alias, as in test_needs_you.mts.
registerHooks({
  resolve: (specifier, context, next) =>
    specifier.startsWith('@/')
      ? next(new URL(`../app/src/${specifier.slice(2)}.ts`, import.meta.url).href, context)
      : next(specifier, context),
});
const { turnReasonRows, turnReasonSummary } = await import('../app/src/lib/turn-reasons.ts');

function entry(reason: string, runs: number, cost_usd = 0, cost_reported_runs = 0): TurnReasonStats {
  return { reason: reason as TurnReason, runs, cost_usd, cost_reported_runs };
}

test('each reason shows its turns and how many of them the cost covers', () => {
  const rows = turnReasonRows({
    by_reason: [entry('agent', 3, 1.5, 2), entry('person', 1, 0.2, 1), entry('unblocked', 1)],
  });
  assert.deepEqual(
    rows.map((row) => [row.label, row.turns, row.cost]),
    [
      ['Other agents', '3 turns', '$1.50 API-equivalent est. (2 of 3 runs reported)'],
      ['People', '1 turn', '$0.20 API-equivalent est.'],
      ['Unblocked tasks', '1 turn', 'cost not reported'],
    ],
  );
});

test('the summary names the biggest reasons and counts the rest', () => {
  const by_reason = [entry('agent', 9), entry('person', 4), entry('schedule', 2), entry('work_queue', 1)];
  assert.equal(
    turnReasonSummary({ by_reason }),
    'Other agents 9 · People 4 · Scheduled autopilots 2 · 1 more',
  );
});

test('an older hub shows nothing and a newer reason keeps its name', () => {
  assert.deepEqual(turnReasonRows({}), []);
  assert.equal(turnReasonSummary(undefined), '');
  assert.equal(turnReasonRows({ by_reason: [entry('pr_conflict', 1)] })[0]?.label, 'pr conflict');
});
