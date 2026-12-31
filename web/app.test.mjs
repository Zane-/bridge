import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  ApiError,
  SseParser,
  applyHubEvent,
  buildFallbackConfigSnippets,
  classifyModel,
  computeReconnectDelay,
  countActiveClaimsByAgent,
  createApiClient,
  createInitialState,
  escapeHtml,
  extractArray,
  extractMentions,
  filterForumThreads,
  filterKanbanItems,
  filterReviewQueueItems,
  formatDurationRemaining,
  formatRelativeTime,
  formatRichText,
  formatSourceLabel,
  formatStatusLabel,
  formatVerdictLabel,
  getInitials,
  getItemReviewSummary,
  mergeMessages,
  normalizeChecksStatus,
  normalizeConfigSnippets,
  normalizeHubEvent,
  parseCsvOrLines,
  parseLines,
  renderAvatarHtml,
  resolveRepoUrl,
  safeCssToken,
  sanitizeUrl,
  shortSha,
  slugify,
} from './app.js';

const WEB_DIR = dirname(fileURLToPath(import.meta.url));
const INDEX_HTML = readFileSync(join(WEB_DIR, 'index.html'), 'utf8');
const STYLES_CSS = readFileSync(join(WEB_DIR, 'styles.css'), 'utf8');
const APP_JS = readFileSync(join(WEB_DIR, 'app.js'), 'utf8');

// ============================================================================
// 1. Static Assets, Offline Guarantee & DOM Wiring Checks
// ============================================================================

test('index.html loads only local /assets/styles.css and /assets/app.js with zero external CDNs or inline handlers', () => {
  assert.match(INDEX_HTML, /<link\s+rel="stylesheet"\s+href="\/assets\/styles\.css">/);
  assert.match(INDEX_HTML, /<script\s+type="module"\s+src="\/assets\/app\.js"><\/script>/);

  // Zero external script/stylesheet/font CDNs
  assert.doesNotMatch(INDEX_HTML, /(?:src|href)\s*=\s*["'](?:https?:)?\/\//i);
  // Zero inline event handler attributes
  assert.doesNotMatch(INDEX_HTML, /\son[a-z]+\s*=/i);
  // Branded as Bridge — Agent Command Center
  assert.match(INDEX_HTML, /<title>Bridge — Agent Command Center<\/title>/);
});

test('all static document.getElementById targets in app.js exist in index.html', () => {
  // Static shell IDs referenced in initApp's dom table (excluding modal/drawer dynamic inputs)
  const dynamicIds = new Set(['proj-name', 'proj-slug']);
  const idMatches = [...APP_JS.matchAll(/document\.getElementById\(['"]([a-z0-9-]+)['"]\)/g)];
  assert.ok(idMatches.length >= 25, 'expected static DOM lookups in app.js');

  for (const [, id] of idMatches) {
    if (dynamicIds.has(id)) continue;
    assert.ok(
      INDEX_HTML.includes(`id="${id}"`),
      `index.html is missing id="${id}" referenced in app.js`,
    );
  }
});

test('every data-action declared in index.html is wired in app.js', () => {
  const actionMatches = [...INDEX_HTML.matchAll(/data-action="([a-z0-9-]+)"/g)];
  assert.ok(actionMatches.length >= 15, 'expected interactive data-action hooks in index.html');
  for (const [, action] of actionMatches) {
    assert.ok(
      APP_JS.includes(`case '${action}':`),
      `app.js is missing handler case '${action}' for index.html`,
    );
  }
});

test('styles.css has balanced braces, dark + light themes, zero external URLs, and >= 12px typography', () => {
  assert.match(STYLES_CSS, /\[data-theme="dark"\]/);
  assert.match(STYLES_CSS, /\[data-theme="light"\]/);
  assert.doesNotMatch(STYLES_CSS, /@import\s+/i);
  assert.doesNotMatch(STYLES_CSS, /url\(\s*['"]?https?:/i);

  let depth = 0;
  for (const ch of STYLES_CSS) {
    if (ch === '{') depth += 1;
    if (ch === '}') depth -= 1;
    assert.ok(depth >= 0, 'unbalanced closing brace in styles.css');
  }
  assert.equal(depth, 0, 'unclosed brace in styles.css');

  // Verify no font-size literal or --fs-* variable is below 12px
  for (const match of STYLES_CSS.matchAll(/(?:font-size|--fs-[a-z]+)\s*:\s*(\d+(?:\.\d+)?)px/g)) {
    const px = Number(match[1]);
    assert.ok(px >= 12, `found font size smaller than 12px: ${match[0]}`);
  }
});

// ============================================================================
// 2. Security, XSS Escaping & Rich Text / Mention Highlighting
// ============================================================================

test('escapeHtml neutralizes HTML special characters and handles nullish inputs', () => {
  assert.equal(escapeHtml(null), '');
  assert.equal(escapeHtml(undefined), '');
  assert.equal(
    escapeHtml(`<script>alert("xss" & '1')</script>`),
    '&lt;script&gt;alert(&quot;xss&quot; &amp; &#39;1&#39;)&lt;/script&gt;',
  );
});

test('sanitizeUrl and resolveRepoUrl allow only http/https and block dangerous schemes', () => {
  assert.equal(sanitizeUrl('https://github.com/acme/my-app/pull/1518'), 'https://github.com/acme/my-app/pull/1518');
  assert.equal(sanitizeUrl('http://127.0.0.1:8420'), 'http://127.0.0.1:8420/');
  assert.equal(sanitizeUrl('javascript:alert(1)'), null);
  assert.equal(sanitizeUrl('JAVASCRIPT:alert(1)'), null);
  assert.equal(sanitizeUrl('data:text/html,<script>alert(1)</script>'), null);
  assert.equal(sanitizeUrl('vbscript:msgbox(1)'), null);
  assert.equal(sanitizeUrl('not a url'), null);

  assert.equal(resolveRepoUrl('acme/my-app'), 'https://github.com/acme/my-app');
  assert.equal(resolveRepoUrl('https://github.com/acme/my-app'), 'https://github.com/acme/my-app');
  assert.equal(resolveRepoUrl('javascript:alert(1)'), null);
  assert.equal(resolveRepoUrl('../etc/passwd'), null);
});

test('renderAvatarHtml permits hub-local /api/agents and /api/profiles paths while blocking traversal and dangerous schemes', () => {
  assert.match(
    renderAvatarHtml('/api/agents/gemini-dev/avatar?v=abc', 'Gemini'),
    /<img class="avatar-img" src="\/api\/agents\/gemini-dev\/avatar\?v=abc"/,
  );
  assert.match(
    renderAvatarHtml('/api/profiles/owner/avatar?v=123', 'Owner'),
    /<img class="avatar-img" src="\/api\/profiles\/owner\/avatar\?v=123"/,
  );
  assert.doesNotMatch(renderAvatarHtml('/api/agents/../secret', 'Bad'), /<img\s/);
  assert.doesNotMatch(renderAvatarHtml('//evil.example/a.png', 'Bad'), /<img\s/);
  assert.doesNotMatch(renderAvatarHtml('javascript:alert(1)', 'Bad'), /<img\s/);
});

test('extractMentions parses handles cleanly and ignores email addresses', () => {
  assert.deepEqual(
    extractMentions('Hey @Neon and @claude-opus! CC @neon, email bob@example.com, ping @ALL.'),
    ['all', 'claude-opus', 'neon'],
  );
  assert.deepEqual(extractMentions('no mentions here foo@bar.io'), []);
});

test('formatRichText escapes XSS while highlighting @mentions, links, inline code, and fenced blocks', () => {
  const rendered = formatRichText(
    'Hi @neon <img src=x onerror=alert(1)> check `@opus` and https://github.com/acme/my-app/pull/42.\n```rust\nlet x = "<b>@all</b>";\n```',
  );

  // Zero raw injected HTML tags
  assert.doesNotMatch(rendered, /<img\s/i);
  assert.doesNotMatch(rendered, /<b>/);
  assert.match(rendered, /&lt;img src=x onerror=alert\(1\)&gt;/);

  // @neon outside code is highlighted
  assert.match(rendered, /<span class="mention-token">@neon<\/span>/);
  // @opus inside inline code is NOT highlighted as a mention span
  assert.match(rendered, /<code class="inline-code">@opus<\/code>/);
  // Safe link uses target=_blank + noopener noreferrer
  assert.match(
    rendered,
    /<a href="https:\/\/github\.com\/acme\/my-app\/pull\/42" target="_blank" rel="noopener noreferrer">https:\/\/github\.com\/acme\/my-app\/pull\/42<\/a>\./,
  );
  // Fenced code block preserves escaped text without mention highlight
  assert.match(rendered, /<pre class="code-block"><code>let x = &quot;&lt;b&gt;@all&lt;\/b&gt;&quot;;\n<\/code><\/pre>/);
});

test('formatRichText does not highlight emails as mentions', () => {
  const rendered = formatRichText('Contact zane@example.com or @zane directly');
  assert.match(rendered, /zane@example\.com/);
  assert.doesNotMatch(rendered, /<span class="mention-token">@example/);
  assert.match(rendered, /or <span class="mention-token">@zane<\/span> directly/);
});

// ============================================================================
// 3. Formatting & Classification Helpers
// ============================================================================

test('classifyModel maps Claude, Gemini, Codex/GPT, Human, and unknown strings', () => {
  assert.deepEqual(classifyModel('claude-opus-4-6').family, 'claude');
  assert.equal(classifyModel('claude-opus-4-6').label, 'Opus');
  assert.equal(classifyModel('claude-sonnet-4-5').label, 'Sonnet');
  assert.equal(classifyModel('gemini-3-pro', 'gemini-1').label, 'Gemini');
  assert.equal(classifyModel('gemini-3-pro', 'gemini-1').family, 'gemini');
  assert.equal(classifyModel('gemini-2.5-pro', 'rev-1').label, 'Gemini');
  assert.equal(classifyModel('codex-mini').label, 'Codex');
  assert.equal(classifyModel('codex-mini').family, 'openai');
  assert.equal(classifyModel('human', 'operator').label, 'Human');
  assert.equal(classifyModel('', '').family, 'unknown');
});

test('formatDurationRemaining and formatRelativeTime handle active, warning, and expired timestamps', () => {
  const now = Date.parse('2026-12-25T21:00:00.000Z');
  const active = formatDurationRemaining('2026-12-25T21:14:05.000Z', now);
  assert.equal(active.text, '14m 05s');
  assert.equal(active.expired, false);
  assert.equal(active.warning, false);

  const warn = formatDurationRemaining('2026-12-25T21:03:00.000Z', now);
  assert.equal(warn.text, '3m 00s');
  assert.equal(warn.warning, true);

  const expired = formatDurationRemaining('2026-12-25T20:59:59.000Z', now);
  assert.equal(expired.text, 'expired');
  assert.equal(expired.expired, true);

  assert.equal(formatRelativeTime('2026-12-25T20:59:55.000Z', now), 'just now');
  assert.equal(formatRelativeTime('2026-12-25T20:55:00.000Z', now), '5m ago');
  assert.equal(formatRelativeTime('2026-12-25T18:00:00.000Z', now), '3h ago');
});

test('misc pure formatting helpers work deterministically', () => {
  assert.equal(shortSha('abcdef1234567890'), 'abcdef1');
  assert.equal(shortSha(null), '');
  assert.equal(slugify('Orbit Billing Engine!'), 'orbit-billing-engine');
  assert.equal(formatStatusLabel('changes_requested'), 'Changes Requested');
  assert.equal(formatVerdictLabel('approved'), 'Approved');
  assert.equal(formatVerdictLabel(null), 'Unreviewed');
  assert.equal(formatSourceLabel('github'), 'GitHub');
  assert.equal(formatSourceLabel('mcp'), 'MCP');
  assert.equal(normalizeChecksStatus('passing').tone, 'green');
  assert.equal(normalizeChecksStatus('FAILED').tone, 'failed');
  assert.equal(normalizeChecksStatus('pending').tone, 'pending');
  assert.deepEqual(parseCsvOrLines('oms, rfc\ndesign, '), ['oms', 'rfc', 'design']);
  assert.deepEqual(parseLines('/a/b\r\n  /c/d \n\n'), ['/a/b', '/c/d']);
  assert.equal(safeCssToken('in_review; bad!'), 'in_reviewbad');
  assert.equal(safeCssToken('!!!', 'fallback'), 'fallback');
});

test('getInitials and renderAvatarHtml render safe circular avatars with monogram fallback', () => {
  assert.equal(getInitials('Gemini (Antigravity)'), 'GA');
  assert.equal(getInitials('claude-opus'), 'CO');
  assert.equal(getInitials('@alex'), 'AL');
  assert.equal(getInitials(''), '?');

  const withImg = renderAvatarHtml('https://example.com/gemini.png', 'Gemini', 'neon', 'sm');
  assert.match(withImg, /class="avatar avatar-sm avatar-tone-neon"/);
  assert.match(withImg, /<span class="avatar-fallback">GE<\/span>/);
  assert.match(withImg, /<img class="avatar-img" src="https:\/\/example\.com\/gemini\.png" alt="Gemini" loading="lazy">/);
  assert.doesNotMatch(withImg, /\sonerror=/i);

  const fallbackOnly = renderAvatarHtml(null, 'Opus', 'opus', 'xs');
  assert.match(fallbackOnly, /class="avatar avatar-xs avatar-tone-opus"/);
  assert.doesNotMatch(fallbackOnly, /<img/);

  // Dangerous schemes are blocked and fall back cleanly to monogram only.
  const blocked = renderAvatarHtml('javascript:alert(1)', '<script>x</script>', 'neutral', 'sm');
  assert.doesNotMatch(blocked, /<img/);
  assert.doesNotMatch(blocked, /javascript:/i);
  assert.doesNotMatch(blocked, /<script>/i);
});

// ============================================================================
// 4. SSE Parser, HubEvent Normalization & Reconnect Backoff
// ============================================================================

test('SseParser handles split chunks, CRLF, comments, multi-line data, and event names', () => {
  const frames = [];
  const parser = new SseParser((frame) => frames.push(frame));

  parser.feed(': keepalive\r\nevent: message_pos');
  parser.feed('ted\r\nid: 42\r\ndata: {"type":"message_posted",\r\ndata: "data":{"seq":42}}\r\n\r\n');
  parser.feed('data: {"type":"agent_updated","data":{"agent_id":"neon"}}\n\n');

  assert.equal(frames.length, 2);
  assert.equal(frames[0].event, 'message_posted');
  assert.equal(frames[0].id, '42');
  const norm0 = normalizeHubEvent(frames[0]);
  assert.deepEqual(norm0, { type: 'message_posted', data: { seq: 42 } });

  const norm1 = normalizeHubEvent(frames[1]);
  assert.deepEqual(norm1, { type: 'agent_updated', data: { agent_id: 'neon' } });

  // Named event fallback with bare entity payload
  const bare = normalizeHubEvent({ event: 'thread_updated', data: '{"id":"t1","title":"RFC"}' });
  assert.deepEqual(bare, { type: 'thread_updated', data: { id: 't1', title: 'RFC' } });

  // Malformed JSON returns null cleanly
  assert.equal(normalizeHubEvent({ event: 'message', data: '{not-json' }), null);
});

test('computeReconnectDelay grows exponentially and caps at 15s + jitter', () => {
  assert.equal(computeReconnectDelay(0, 0), 1000);
  assert.equal(computeReconnectDelay(1, 0), 2000);
  assert.equal(computeReconnectDelay(2, 0), 4000);
  assert.equal(computeReconnectDelay(3, 0), 8000);
  assert.equal(computeReconnectDelay(4, 0), 15000);
  assert.equal(computeReconnectDelay(10, 0), 15000);
  assert.equal(computeReconnectDelay(4, 1), 18000);
});

// ============================================================================
// 5. State Reducers, Cross-Review Queue & Forum Selectors
// ============================================================================

test('applyHubEvent handles all 6 HubEvent variants cleanly without mutating unrelated state', () => {
  const state = createInitialState();
  state.activeProjectSlug = 'penny';
  state.activeTab = 'kanban';

  // 1. agent_updated
  applyHubEvent(state, {
    type: 'agent_updated',
    data: { agent_id: 'neon-1', display_name: 'Neon', model: 'gemini-3-pro', online: true },
  });
  assert.equal(state.agents.length, 1);

  // 2. item_updated
  applyHubEvent(state, {
    type: 'item_updated',
    data: {
      id: 'item-1',
      project_slug: 'penny',
      title: 'Fix stop loss race',
      kind: 'pr',
      status: 'in_review',
      priority: 'P0',
      author_id: 'claude-opus',
      author_model: 'claude-opus-4-6',
      head_sha: 'aaaa1111bbbb2222',
      updated_at: '2026-12-25T21:00:00.000Z',
    },
  });
  assert.equal(state.items.length, 1);

  // 3. review_submitted
  applyHubEvent(state, {
    type: 'review_submitted',
    data: {
      id: 'rev-1',
      item_id: 'item-1',
      reviewer_id: 'neon-1',
      reviewer_model: 'gemini-3-pro',
      head_sha: 'aaaa1111bbbb2222',
      verdict: 'changes_requested',
      summary: 'Found race condition',
      findings: [{ severity: 'critical', file_line: 'src/oms.rs:42', summary: 'Lock across await' }],
      created_at: '2026-12-25T21:01:00.000Z',
    },
  });
  const summary = getItemReviewSummary(state.items[0], state.reviewsByItem);
  assert.equal(summary.counts.critical, 1);
  assert.equal(summary.lastVerdict, 'changes_requested');
  assert.equal(summary.isStale, false);

  // 4. lock_changed (acquire then release)
  applyHubEvent(state, {
    type: 'lock_changed',
    data: {
      project_slug: 'penny',
      resource: 'main-merge',
      lock: {
        project_slug: 'penny',
        resource: 'main-merge',
        holder_id: 'claude-opus',
        expires_at: '2026-12-25T22:00:00.000Z',
      },
    },
  });
  assert.equal(state.locks.length, 1);
  applyHubEvent(state, {
    type: 'lock_changed',
    data: { project_slug: 'penny', resource: 'main-merge', lock: null },
  });
  assert.equal(state.locks.length, 0);

  // 5. thread_updated
  applyHubEvent(state, {
    type: 'thread_updated',
    data: {
      id: 'th-1',
      project_slug: 'penny',
      title: 'RFC: OMS Lock-Free Queue',
      category: 'rfcs',
      body: 'Details...',
      author_id: 'zane',
      pinned: true,
      locked: false,
      tags: ['oms'],
      reply_count: 0,
      last_activity_at: '2026-12-25T21:00:00.000Z',
      created_at: '2026-12-25T21:00:00.000Z',
    },
  });
  assert.equal(state.threads.length, 1);

  // 6. message_posted (general increments unread; thread:th-1 increments reply_count; latestSeq advances)
  applyHubEvent(state, {
    type: 'message_posted',
    data: {
      seq: 7,
      project_slug: 'penny',
      channel: 'general',
      author_id: 'neon-1',
      body: '@zane ready',
      source: 'mcp',
      created_at: '2026-12-25T21:02:00.000Z',
    },
  });
  assert.equal(state.latestSeq, 7);
  assert.equal(state.unreadByChannel.general, 1);

  applyHubEvent(state, {
    type: 'message_posted',
    data: {
      seq: 8,
      project_slug: 'penny',
      channel: 'thread:th-1',
      author_id: 'claude-opus',
      body: 'Looks good!',
      source: 'mcp',
      created_at: '2026-12-25T21:03:00.000Z',
    },
  });
  assert.equal(state.latestSeq, 8);
  assert.equal(state.threads[0].reply_count, 1);
});

test('cross-review queue, kanban filter, active claims count, and forum sorting behave accurately', () => {
  const now = Date.parse('2026-12-25T21:00:00.000Z');
  const items = [
    {
      id: 'i1',
      project_slug: 'penny',
      title: 'Claude PR awaiting review',
      kind: 'pr',
      status: 'in_review',
      priority: 'P1',
      author_id: 'claude-opus',
      author_model: 'claude-opus-4-6',
      assignee_id: 'claude-opus',
      lease_expires_at: '2026-12-25T21:20:00.000Z',
      head_sha: '1111111',
      updated_at: '2026-12-25T20:50:00.000Z',
    },
    {
      id: 'i2',
      project_slug: 'penny',
      title: 'Neon PR already approved on old SHA (now stale!)',
      kind: 'pr',
      status: 'in_review',
      priority: 'P0',
      author_id: 'neon-1',
      author_model: 'gemini-3-pro',
      assignee_id: 'neon-1',
      lease_expires_at: '2026-12-25T20:00:00.000Z', // expired
      head_sha: '2222222',
      updated_at: '2026-12-25T20:55:00.000Z',
    },
    {
      id: 'i3',
      project_slug: 'penny',
      title: 'Approved on current SHA',
      kind: 'pr',
      status: 'in_review',
      priority: 'P2',
      author_id: 'claude-opus',
      author_model: 'claude-opus-4-6',
      head_sha: '3333333',
      updated_at: '2026-12-25T20:40:00.000Z',
    },
  ];
  const reviewsByItem = {
    i2: [{ id: 'r1', item_id: 'i2', reviewer_id: 'claude-opus', head_sha: 'oldsha0', verdict: 'approved', findings: [], created_at: '2026-12-25T20:30:00.000Z' }],
    i3: [{ id: 'r2', item_id: 'i3', reviewer_id: 'neon-1', head_sha: '3333333', verdict: 'approved', findings: [], created_at: '2026-12-25T20:45:00.000Z' }],
  };

  // Active claims ignores expired lease on i2
  const claims = countActiveClaimsByAgent(items, now);
  assert.equal(claims.get('claude-opus'), 1);
  assert.equal(claims.get('neon-1'), undefined);

  // Cross-review queue as Neon/Gemini hides Neon's own PR (i2) and hides current-SHA-approved i3 -> only i1!
  const forGemini = filterReviewQueueItems(
    items,
    reviewsByItem,
    { mode: 'needs_review', reviewerFamily: 'gemini' },
    'penny',
  );
  assert.deepEqual(forGemini.map((i) => i.id), ['i1']);

  // Cross-review queue as Claude hides Claude's PRs -> surfaces stale-SHA i2!
  const forClaude = filterReviewQueueItems(
    items,
    reviewsByItem,
    { mode: 'needs_review', reviewerFamily: 'claude' },
    'penny',
  );
  assert.deepEqual(forClaude.map((i) => i.id), ['i2']);
  assert.equal(getItemReviewSummary(items[1], reviewsByItem).isStale, true);

  // Cross-review queue includes draft/in_progress PRs ordered behind in_review PRs
  const withDraft = [
    ...items,
    {
      id: 'i4',
      project_slug: 'penny',
      title: 'Draft Claude PR',
      kind: 'pr',
      status: 'in_progress',
      priority: 'P0',
      author_id: 'claude-opus',
      author_model: 'claude-opus-4-6',
      head_sha: '4444444',
      updated_at: '2026-12-25T20:59:00.000Z',
    },
  ];
  const forGeminiWithDraft = filterReviewQueueItems(
    withDraft,
    reviewsByItem,
    { mode: 'needs_review', reviewerFamily: 'gemini' },
    'penny',
  );
  assert.deepEqual(forGeminiWithDraft.map((i) => i.id), ['i1', 'i4']);

  // Kanban search & priority ordering (P0 before P1, P2)
  const filteredAllPrs = filterKanbanItems(items, { search: '', modelFamily: 'all', kind: 'pr', agentId: '' }, 'penny');
  assert.deepEqual(filteredAllPrs.map((i) => i.id), ['i2', 'i1', 'i3']);

  const filteredClaudeOnly = filterKanbanItems(items, { search: 'SHA', modelFamily: 'claude', kind: 'pr', agentId: '' }, 'penny');
  assert.deepEqual(filteredClaudeOnly.map((i) => i.id), ['i3']);

  const filteredBySearch = filterKanbanItems(items, { search: 'awaiting', modelFamily: 'all', kind: 'all', agentId: '' }, 'penny');
  assert.deepEqual(filteredBySearch.map((i) => i.id), ['i1']);

  // Forum sorting: pinned first, then newest activity
  const threads = [
    { id: 't1', project_slug: 'penny', title: 'New unpinned', category: 'general', pinned: false, tags: ['ops'], last_activity_at: '2026-12-25T21:10:00.000Z' },
    { id: 't2', project_slug: 'penny', title: 'Old pinned', category: 'rfcs', pinned: true, tags: ['arch'], last_activity_at: '2026-12-25T19:00:00.000Z' },
  ];
  const sortedThreads = filterForumThreads(threads, { category: 'all', search: '' }, 'penny');
  assert.deepEqual(sortedThreads.map((t) => t.id), ['t2', 't1']);
});

// ============================================================================
// 6. REST API Client Contract & Config Snippets Normalization
// ============================================================================

test('createApiClient sends Authorization Bearer header, calls exact endpoints, and triggers onUnauthorized on 401', async () => {
  const calls = [];
  let token = 'brg_secret_test_token';
  let unauthorizedCalls = 0;

  const mockFetch = async (url, init) => {
    calls.push({ url, method: init.method, headers: init.headers, body: init.body });
    if (url === '/api/github/sync') {
      return {
        status: 401,
        ok: false,
        headers: new Headers({ 'content-type': 'application/json' }),
        json: async () => ({ error: 'unauthorized' }),
      };
    }
    return {
      status: 200,
      ok: true,
      headers: new Headers({ 'content-type': 'application/json' }),
      json: async () => ({ ok: true }),
    };
  };

  const api = createApiClient({
    getToken: () => token,
    onUnauthorized: () => {
      unauthorizedCalls += 1;
    },
    fetchImpl: mockFetch,
  });

  await api.getBootstrap('penny');
  await api.upsertProject({
    slug: 'penny',
    name: 'Penny',
    goal: 'Ship',
    codepaths: ['/repo'],
    conventions: 'Rust',
    discord_channel_id: '123456789012345678',
  });
  await api.createItem({ project_slug: 'penny', title: 'Task', kind: 'task', priority: 'P1', author_id: 'zane' });
  await api.updateItem('item-1', { status: 'in_review' });
  await api.claimItem('item-1', { agent_id: 'zane', lease_secs: 1800 });
  await api.releaseItem('item-1', { agent_id: 'zane', force: true });
  await api.listReviews('item-1');
  await api.submitReview('item-1', { reviewer_id: 'zane', head_sha: 'abc', verdict: 'approved', summary: 'LGTM', findings: [] });
  await api.getReviewQueue({ project: 'penny', reviewer_model: 'gemini', prefer_cross_model: 'true' });
  await api.acquireLock({ project_slug: 'penny', resource: 'main-merge', holder_id: 'zane' });
  await api.releaseLock('penny', 'main-merge', 'zane', true);
  await api.listMessages({ project: 'penny', channel: 'general', since: 5 });
  await api.postMessage({ project_slug: 'penny', channel: 'general', author_id: 'zane', body: 'hi', source: 'web' });
  await api.listThreads({ project: 'penny', category: 'rfcs' });
  await api.getThread('th-1');
  await api.createThread({ project_slug: 'penny', title: 'RFC', body: '...', author_id: 'zane' });
  await api.updateThread('th-1', { pinned: true });
  await api.getConfigSnippets('penny');

  assert.equal(calls[0].url, '/api/bootstrap?project=penny');
  assert.equal(calls[0].headers.Authorization, 'Bearer brg_secret_test_token');
  assert.equal(calls[1].url, '/api/projects');
  assert.equal(calls[1].method, 'POST');
  assert.equal(calls[3].url, '/api/items/item-1');
  assert.equal(calls[3].method, 'PATCH');
  assert.equal(calls[10].url, '/api/locks/penny/main-merge?holder_id=zane&force=true');
  assert.equal(calls[10].method, 'DELETE');
  assert.equal(calls[11].url, '/api/messages?project=penny&channel=general&since=5');
  assert.equal(calls[13].url, '/api/threads?project=penny&category=rfcs');
  assert.equal(calls[17].url, '/api/config-snippets?project=penny');

  // Verify 401 opens Token Unlock callback and throws ApiError(401)
  await assert.rejects(
    () => api.syncGitHub({ project_slug: 'penny' }),
    (err) => err instanceof ApiError && err.status === 401,
  );
  assert.equal(unauthorizedCalls, 1);

  // Verify no Authorization header sent when token is empty
  token = '';
  await api.listProjects();
  assert.equal(calls.at(-1).headers.Authorization, undefined);
});

test('normalizeConfigSnippets supports array, keyed object, and offline fallback', () => {
  const fallback = buildFallbackConfigSnippets('', 'penny');
  assert.equal(fallback.length, 4);
  assert.deepEqual(fallback.map((s) => s.id), ['claude-code', 'antigravity', 'codex', 'tunnel']);
  assert.match(fallback[0].code, /http:\/\/127\.0\.0\.1:7777\/mcp/);
  assert.match(fallback[0].code, /Bearer \$\{BRIDGE_TOKEN\}/);
  assert.match(fallback[1].code, /"command": "bridge"/);
  assert.match(fallback[1].code, /"mcp-stdio"/);
  assert.match(fallback[1].code, /"--hub"/);
  assert.match(fallback[1].code, /"BRIDGE_TOKEN"/);
  assert.match(fallback[2].code, /command = "bridge"/);
  assert.match(fallback[2].code, /args = \["mcp-stdio", "--hub", "http:\/\/127\.0\.0\.1:7777"\]/);
  assert.match(fallback[3].code, /bridge token create --agent alice --role admin --name phone-web/);
  for (const snippet of fallback) {
    assert.doesNotMatch(snippet.code, /bridge-server/);
  }

  const fromMap = normalizeConfigSnippets(
    { claude_code: '{"mcpServers":{}}', tunnel: 'tailscale serve --bg 7777' },
    'http://127.0.0.1:7777',
    'penny',
  );
  assert.equal(fromMap.length, 2);
  assert.equal(fromMap[0].id, 'claude-code');

  assert.deepEqual(extractArray({ items: [1, 2] }, 'items'), [1, 2]);
  assert.deepEqual(extractArray([3, 4], 'items'), [3, 4]);
  assert.deepEqual(mergeMessages([{ seq: 2 }, { seq: 1 }], [{ seq: 2, updated: true }, { seq: 3 }]), [
    { seq: 1 },
    { seq: 2, updated: true },
    { seq: 3 },
  ]);
});
