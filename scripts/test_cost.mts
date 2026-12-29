import assert from 'node:assert/strict';
import test from 'node:test';

import { agentCostLabel, formatUsd, turnCostLabel } from '../app/src/lib/cost.ts';
import type { AgentRunStats } from '../app/src/types/bridge.ts';

function stats(overrides: Partial<AgentRunStats>): AgentRunStats {
  return {
    agent_id: 'opus-mac',
    days: 7,
    runs: 4,
    succeeded: 4,
    failed: 0,
    timed_out: 0,
    cancelled: 0,
    active: 0,
    cost_usd: 0,
    input_tokens: 0,
    output_tokens: 0,
    ...overrides,
  };
}

test('an unknown or zero cost is never shown as $0.00', () => {
  for (const usd of [null, undefined, 0, Number.NaN]) {
    assert.equal(formatUsd(usd), null);
    assert.equal(turnCostLabel(usd), 'cost not reported');
  }
  assert.equal(turnCostLabel(0.004), '<$0.01 API-equivalent est.');
  assert.equal(turnCostLabel(1.234), '$1.23 API-equivalent est.');
});

test('an agent total says how many runs it covers', () => {
  assert.equal(
    agentCostLabel(stats({ cost_usd: 2.5, cost_reported_runs: 4 })),
    '$2.50 API-equivalent est.',
  );
  assert.equal(
    agentCostLabel(stats({ cost_usd: 2.5, cost_reported_runs: 1 })),
    '$2.50 API-equivalent est. (1 of 4 runs reported)',
  );
  assert.equal(agentCostLabel(stats({ cost_reported_runs: 0 })), 'cost not reported');
  // A hub that predates per-turn costs sends inflated totals and no coverage count.
  assert.equal(agentCostLabel(stats({ cost_usd: 9 })), 'cost not reported');
});
