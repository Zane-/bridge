import assert from 'node:assert/strict';
import test from 'node:test';

import { notStartedNotes, sameNotStarted } from '../app/src/lib/not-started.ts';
import type { NotStarted } from '../app/src/types/bridge.ts';

const entry = (agent_id: string, reason: string, waiting = true): NotStarted => ({
  agent_id,
  reason,
  waiting,
  since: '2026-12-29T00:00:00Z',
});
const name = (id: string) => ({ 'opus-mac': 'Opus', 'neon-mac': 'Neon' })[id] ?? `@${id}`;

test('agents held for the same reason share a line', () => {
  const notes = notStartedNotes(
    [
      entry('neon-mac', 'paused'),
      entry('opus-mac', 'agent_off', false),
      entry('sonnet', 'paused'),
    ],
    name,
  );
  assert.deepEqual(
    notes.map((note) => [note.waiting, note.text]),
    [
      [
        true,
        'Neon and @sonnet are waiting: the dispatcher is paused. This starts once someone resumes it.',
      ],
      [false, "Opus didn't start: auto-routing is switched off in the agent settings."],
    ],
  );
});

test('a reason from a newer hub still names the agent', () => {
  assert.equal(notStartedNotes([entry('opus-mac', 'new_one')], name)[0].text, 'Opus is waiting.');
  assert.deepEqual(notStartedNotes(undefined, name), []);
});

test('a usage limit says when it resets, and the later time if two differ', () => {
  const limited = (agent: string, until?: string) => ({ ...entry(agent, 'usage_limit'), until });
  const [note] = notStartedNotes(
    [limited('opus-mac', '2026-12-29T10:05:00.000Z'), limited('neon-mac', '2026-12-29T12:35:00.000Z')],
    name,
  );
  assert.match(note.text, /^Opus and Neon are waiting: .* after it resets, \w+ \d+, \d+:35.[AP]M\.$/);
  assert.match(notStartedNotes([limited('opus-mac')], name)[0].text, /starts after it resets\.$/);
  assert.ok(!sameNotStarted([limited('opus-mac', 'a')], [limited('opus-mac', 'b')]));
});

test('a message is redrawn when a reason changes or goes away', () => {
  const held = [entry('opus-mac', 'daily_cap')];
  assert.ok(sameNotStarted(undefined, []));
  assert.ok(sameNotStarted(held, [entry('opus-mac', 'daily_cap')]));
  assert.ok(!sameNotStarted(held, [entry('opus-mac', 'scope_busy')]));
  assert.ok(!sameNotStarted(held, undefined));
});
