import type { AgentRunStats } from '@/types/bridge';

export const COST_NOT_REPORTED = 'cost not reported';

/** `$1.23`, `<$0.01` for smaller amounts, or `null` when there is no figure to show. */
export function formatUsd(usd?: number | null): string | null {
  if (usd == null || !Number.isFinite(usd) || usd <= 0) return null;
  return usd < 0.01 ? '<$0.01' : `$${usd.toFixed(2)}`;
}

/** One turn's cost. It is what the API would charge, not what a subscription is billed. */
export function turnCostLabel(usd?: number | null): string {
  const amount = formatUsd(usd);
  return amount ? `${amount} API-equivalent est.` : COST_NOT_REPORTED;
}

/** A summed cost, saying so when some runs in the window reported none. */
export function agentCostLabel(
  stats: Pick<AgentRunStats, 'runs' | 'cost_usd' | 'cost_reported_runs'>,
): string {
  const covered = stats.cost_reported_runs ?? 0;
  const amount = covered > 0 ? formatUsd(stats.cost_usd) : null;
  if (!amount) return COST_NOT_REPORTED;
  const partial = covered < stats.runs ? ` (${covered} of ${stats.runs} runs reported)` : '';
  return `${amount} API-equivalent est.${partial}`;
}
