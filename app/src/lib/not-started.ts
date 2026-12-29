import type { Message, NotStarted, NotStartedReason } from '@/types/bridge';

/** What each reason says after "Opus is waiting: " or "Opus didn't start: ", for one agent or several. */
const REASONS: Record<NotStartedReason, string> = {
  paused: 'the dispatcher is paused. This starts once someone resumes it.',
  scope_busy: 'an earlier message here comes first.',
  at_capacity: 'already running as many turns as allowed. This starts when one ends.',
  daily_cap: 'out of turns for today. This starts after midnight UTC, or once the limit is raised.',
  usage_limit: 'the usage limit is reached. This starts after it resets.',
  goal_budget: 'the goal behind this is out of turns for today. This starts after midnight UTC.',
  member_limit: 'the person who asked is out of turns for today. This starts after midnight UTC.',
  work_busy: 'another agent is editing the same work. This starts when that is done.',
  project_off: 'auto-routing is off for this project.',
  agent_off: 'auto-routing is switched off in the agent settings.',
  not_allowed: 'not allowed to work on this project.',
  untrusted_source: "messages from outside Bridge can't start agents.",
  untrusted_author: "the author can't start agents.",
  bounce_cap: 'agents went back and forth too long without a person. Mention the agent yourself to go on.',
  listening: 'already listening in an open session, so the message went there.',
};

export interface NotStartedNote {
  key: string;
  waiting: boolean;
  text: string;
}

function joinNames(names: string[]): string {
  if (names.length < 2) return names.join('');
  return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;
}

/** The day and minute in the reader's own time zone. */
function resetTime(iso: string): string {
  return new Date(iso).toLocaleString('en-US', {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  });
}

/** One line per reason. A reason this app doesn't know still says which agents it is about. */
export function notStartedNotes(
  entries: NotStarted[] | undefined,
  nameOf: (agentId: string) => string,
): NotStartedNote[] {
  const byReason = new Map<string, NotStarted[]>();
  for (const entry of entries ?? []) {
    const group = byReason.get(entry.reason);
    if (group) group.push(entry);
    else byReason.set(entry.reason, [entry]);
  }
  return Array.from(byReason, ([reason, group]) => {
    const names = joinNames(group.map((entry) => nameOf(entry.agent_id)));
    const { waiting } = group[0];
    const lead = waiting ? `${names} ${group.length > 1 ? 'are' : 'is'} waiting` : `${names} didn't start`;
    const latest = group.reduce((a, b) => ((b.until ?? '') > (a.until ?? '') ? b : a)).until;
    const why =
      reason === 'usage_limit' && latest
        ? `the usage limit is reached. This starts after it resets, ${resetTime(latest)}.`
        : REASONS[reason as NotStartedReason];
    return { key: reason, waiting, text: why ? `${lead}: ${why}` : `${lead}.` };
  });
}

export function sameNotStarted(a: Message['not_started'], b: Message['not_started']): boolean {
  const la = a ?? [];
  const lb = b ?? [];
  return (
    la.length === lb.length &&
    la.every(
      (entry, i) =>
        entry.agent_id === lb[i].agent_id &&
        entry.reason === lb[i].reason &&
        entry.waiting === lb[i].waiting &&
        (entry.until ?? null) === (lb[i].until ?? null),
    )
  );
}
