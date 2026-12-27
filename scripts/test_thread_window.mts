import assert from 'node:assert/strict';
import test from 'node:test';

import {
  computeInitialVisibleStart,
  expandEarlierWindow,
  extractFirstBlockSlice,
  hasRichEmbedHint,
  INITIAL_VISIBLE_THREAD_REPLIES,
  reconcileAgentProfilesMap,
  revealReplyIndex,
  shouldFoldRawMarkdown,
  THREAD_LOAD_OLDER_STEP,
  toListIndex,
  toVisibleReplyIndex,
} from '../app/src/lib/thread-window.ts';
import type { AgentPresence } from '../app/src/types/bridge.ts';

function makeAgent(overrides: Partial<AgentPresence> & { agent_id: string }): AgentPresence {
  return {
    agent_id: overrides.agent_id,
    display_name: overrides.display_name ?? overrides.agent_id,
    model: overrides.model ?? 'test',
    role: overrides.role ?? 'agent',
    avatar_url: overrides.avatar_url ?? null,
    online: overrides.online ?? true,
    status_text: overrides.status_text ?? null,
    last_seen: overrides.last_seen ?? '2026-12-27T19:00:00Z',
    current_task: null,
    active_run_count: 0,
  };
}

test('computeInitialVisibleStart collapses older replies on long threads while keeping short threads intact', () => {
  assert.equal(computeInitialVisibleStart(0), 0);
  assert.equal(computeInitialVisibleStart(12), 0);
  assert.equal(computeInitialVisibleStart(INITIAL_VISIBLE_THREAD_REPLIES), 0);
  assert.equal(computeInitialVisibleStart(206), 206 - INITIAL_VISIBLE_THREAD_REPLIES);
});

test('expandEarlierWindow and revealReplyIndex cleanly reveal earlier search/jump targets', () => {
  let start = computeInitialVisibleStart(200); // 165
  assert.equal(start, 165);

  start = expandEarlierWindow(start); // 125
  assert.equal(start, 165 - THREAD_LOAD_OLDER_STEP);

  // Target already inside window keeps start unchanged
  assert.equal(revealReplyIndex(start, 150), 125);
  assert.equal(toVisibleReplyIndex(150, 125), 25);

  // Target earlier than window expands cleanly with 3-reply context buffer
  const revealed = revealReplyIndex(start, 12);
  assert.equal(revealed, 9);
  assert.equal(toVisibleReplyIndex(12, revealed), 3);

  // Near-start target clamps cleanly to 0
  assert.equal(revealReplyIndex(start, 1), 0);

  // Inverted list maps newest reply (allIndex=199 in 35-item slice starting at 165) to index 0
  assert.equal(toListIndex(199, 165, 35, true), 0);
  assert.equal(toListIndex(165, 165, 35, true), 34);
  assert.equal(toListIndex(199, 165, 35, false), 34);
  assert.equal(toListIndex(165, 165, 35, false), 0);
  assert.equal(toListIndex(100, 165, 35, true), -1);
});

test('reconcileAgentProfilesMap preserves exact Map reference across presence heartbeats and status churn', () => {
  const initial = reconcileAgentProfilesMap(new Map(), [
    makeAgent({ agent_id: 'neon-mac', display_name: 'Neon', avatar_url: '/neon.png', online: true }),
    makeAgent({ agent_id: 'opus-mac', display_name: 'Tuppence', avatar_url: '/tuppence.png', online: true }),
  ]);

  // Heartbeat updates last_seen, status_text, online — profile map reference MUST stay identical!
  const afterHeartbeat = reconcileAgentProfilesMap(initial, [
    makeAgent({
      agent_id: 'neon-mac',
      display_name: 'Neon',
      avatar_url: '/neon.png',
      online: false,
      status_text: 'Working in worktree',
      last_seen: '2026-12-27T19:25:00Z',
    }),
    makeAgent({
      agent_id: 'opus-mac',
      display_name: 'Tuppence',
      avatar_url: '/tuppence.png',
      online: true,
      status_text: 'Reviewing PR #42',
      last_seen: '2026-12-27T19:25:02Z',
    }),
  ]);
  assert.equal(afterHeartbeat, initial);

  // Actual display_name or avatar_url change yields a fresh Map
  const afterRename = reconcileAgentProfilesMap(initial, [
    makeAgent({ agent_id: 'neon-mac', display_name: 'Neon v2', avatar_url: '/neon.png' }),
    makeAgent({ agent_id: 'opus-mac', display_name: 'Tuppence', avatar_url: '/tuppence.png' }),
  ]);
  assert.notEqual(afterRename, initial);
  assert.equal(afterRename.get('neon-mac')?.display_name, 'Neon v2');
});

test('extractFirstBlockSlice and hasRichEmbedHint fast-slice long text reports while preserving embeds', () => {
  const longReport = [
    'Shipped **PR #43** on `main` with full verification.',
    '',
    '- Bullet 1 with `code` and #42',
    '- Bullet 2 with a long explanation',
    '- Bullet 3',
    '- Bullet 4',
    '- Bullet 5',
    '',
    '```ts\nconst x = 1;\n```',
    'Trailing paragraph that should never be scanned while folded.',
  ].join('\n');

  assert.equal(shouldFoldRawMarkdown(longReport), true);
  assert.equal(hasRichEmbedHint(longReport), false);
  assert.equal(
    extractFirstBlockSlice(longReport),
    'Shipped **PR #43** on `main` with full verification.',
  );

  // Short message is not folded
  assert.equal(shouldFoldRawMarkdown('Looks good to me!'), false);

  // Message containing an image or HTML preview stays unfolded so rich embeds render inline
  assert.equal(hasRichEmbedHint(`${longReport}\n\n![Shot](/api/attachments/12345678)`), true);
  assert.equal(hasRichEmbedHint('```html\n<div>Preview</div>\n```'), true);
});
