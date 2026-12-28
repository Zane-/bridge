import assert from 'node:assert/strict';
import test from 'node:test';

import {
  reconcileItemHeadContext,
  resolveDiffStaleness,
} from '../app/src/lib/diff-anchors.ts';
import {
  formatFileRefLabel,
  isPdfFile,
  sanitizeCacheSegment,
  sanitizeDownloadFilename,
} from '../app/src/lib/project-files.ts';
import { summarizeEffectiveSkills } from '../app/src/lib/project-skills.ts';

test('formatFileRefLabel labels thread OP, item description, message seq, and omits suffix otherwise', () => {
  assert.equal(
    formatFileRefLabel({ channel: 'thread:1448cc98-1111-2222-3333-444455556666', message_seq: null }),
    'thread:1448cc98 · OP',
  );
  assert.equal(
    formatFileRefLabel({ channel: 'thread:1448cc98-1111-2222-3333-444455556666', message_seq: 42 }),
    'thread:1448cc98 · #42',
  );
  assert.equal(
    formatFileRefLabel({ channel: 'item:ea79eea7-c0bf-49d4-ad79-9a88a5c15884', message_seq: null }),
    'item:ea79eea7 · description',
  );
  assert.equal(
    formatFileRefLabel({ channel: 'item:ea79eea7-c0bf-49d4-ad79-9a88a5c15884', message_seq: 948 }),
    'item:ea79eea7 · #948',
  );
  assert.equal(
    formatFileRefLabel({ channel: 'general', message_seq: null }),
    '#general',
  );
  assert.equal(
    formatFileRefLabel({ channel: 'reviews', message_seq: undefined }),
    '#reviews',
  );
  assert.equal(
    formatFileRefLabel({ channel: 'general', message_seq: 17 }),
    '#general · #17',
  );
});

test('isPdfFile and download sanitization handle MIME types, traversal, and long names', () => {
  assert.equal(isPdfFile({ content_type: 'application/pdf', filename: 'spec.bin' }), true);
  assert.equal(isPdfFile({ content_type: 'application/octet-stream', filename: 'Report.PDF' }), true);
  assert.equal(isPdfFile({ content_type: 'text/plain', filename: 'notes.txt' }), false);

  assert.equal(sanitizeCacheSegment('../../att/123'), 'att_123');
  assert.equal(sanitizeCacheSegment('...'), 'file');
  assert.equal(sanitizeDownloadFilename('../../evil/report.pdf'), 'report.pdf');
  assert.equal(sanitizeDownloadFilename('a\\b\\my:file?.pdf'), 'my_file_.pdf');
  assert.equal(sanitizeDownloadFilename('...'), 'attachment');
  const longName = sanitizeDownloadFilename(`${'a'.repeat(160)}.pdf`);
  assert.equal(longName.length, 120);
  assert.equal(longName.endsWith('.pdf'), true);
});

test('summarizeEffectiveSkills deduplicates admin overrides and suppressions by lowercase name', () => {
  const mk = (
    id: string,
    name: string,
    source: 'admin' | 'repo',
    enabled: boolean,
  ) => ({
    id,
    project_slug: 'bridge',
    name,
    description: '',
    body: 'playbook',
    modes: [],
    enabled,
    source,
    updated_at: '2026-12-28T00:00:00Z',
  });

  // Enabled admin override replaces matching repo skill (counted once, not twice)
  assert.deepEqual(
    summarizeEffectiveSkills([
      mk('r1', 'Rust-Style', 'repo', true),
      mk('a1', 'rust-style', 'admin', true),
    ]),
    { active: 1, total: 1 },
  );

  // Disabled admin suppression shadows matching repo skill regardless of array order
  assert.deepEqual(
    summarizeEffectiveSkills([
      mk('a1', 'rust-style', 'admin', false),
      mk('r1', 'Rust-Style', 'repo', true),
    ]),
    { active: 0, total: 1 },
  );
  assert.deepEqual(
    summarizeEffectiveSkills([
      mk('r1', 'Rust-Style', 'repo', true),
      mk('a1', 'rust-style', 'admin', false),
    ]),
    { active: 0, total: 1 },
  );

  // Distinct skills are counted independently
  assert.deepEqual(
    summarizeEffectiveSkills([
      mk('a1', 'review-guide', 'admin', true),
      mk('r1', 'rust-style', 'repo', true),
      mk('a2', 'disabled-only', 'admin', false),
    ]),
    { active: 2, total: 3 },
  );
});

test('resolveDiffStaleness flags head mismatch even when server diff.stale is false', () => {
  assert.deepEqual(
    resolveDiffStaleness(
      {
        item_id: 'pr-1',
        head_sha: 'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
        stale: false,
        current_head_sha: null,
      },
      'pr-1',
      'bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222',
    ),
    {
      stale: true,
      headMismatch: true,
      latestHeadSha: 'bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222',
    },
  );

  assert.deepEqual(
    resolveDiffStaleness(
      {
        item_id: 'pr-1',
        head_sha: 'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
        stale: true,
        current_head_sha: 'cccc3333cccc3333cccc3333cccc3333cccc3333',
      },
      'pr-1',
      'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
    ),
    {
      stale: true,
      headMismatch: false,
      latestHeadSha: 'cccc3333cccc3333cccc3333cccc3333cccc3333',
    },
  );

  assert.deepEqual(
    resolveDiffStaleness(
      {
        item_id: 'pr-1',
        head_sha: 'AAAA1111aaaa1111aaaa1111aaaa1111aaaa1111',
        stale: false,
        current_head_sha: null,
      },
      'pr-1',
      'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
    ),
    {
      stale: false,
      headMismatch: false,
      latestHeadSha: null,
    },
  );

  assert.deepEqual(
    resolveDiffStaleness(
      {
        item_id: 'other-pr',
        head_sha: 'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
        stale: true,
        current_head_sha: 'bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222',
      },
      'pr-1',
      'aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111',
    ),
    {
      stale: false,
      headMismatch: false,
      latestHeadSha: null,
    },
  );
});

test('reconcileItemHeadContext preserves stale-diff info on head advance and clears drafts across null item transitions', () => {
  // Initial load sets context without clearing anything
  const init = reconcileItemHeadContext({}, 'pr-1', 'aaaa1111');
  assert.deepEqual(init, {
    nextContext: { itemId: 'pr-1', headSha: 'aaaa1111' },
    itemChanged: false,
    headChangedOnSameItem: false,
    clearDrafts: false,
    clearDiffStaleInfo: false,
  });

  // Same-item head advance: child PrDiffViewer effect sets stale/targetMismatch first,
  // then parent ItemDetailScreen effect runs — parent clears drafts but must NOT clear diffStaleInfo.
  const childDiffStaleness = resolveDiffStaleness(
    { item_id: 'pr-1', head_sha: 'aaaa1111', stale: false, current_head_sha: null },
    'pr-1',
    'bbbb2222',
  );
  assert.equal(childDiffStaleness.stale, true);
  assert.equal(childDiffStaleness.headMismatch, true);

  let diffStaleInfo: { stale: boolean; targetMismatch: boolean } | null = {
    stale: childDiffStaleness.stale,
    targetMismatch: childDiffStaleness.headMismatch,
  };
  const headAdvance = reconcileItemHeadContext(init.nextContext, 'pr-1', 'bbbb2222');
  assert.equal(headAdvance.headChangedOnSameItem, true);
  assert.equal(headAdvance.clearDrafts, true);
  assert.equal(headAdvance.clearDiffStaleInfo, false);
  if (headAdvance.clearDiffStaleInfo) {
    diffStaleInfo = null;
  }
  assert.deepEqual(diffStaleInfo, { stale: true, targetMismatch: true });

  // Transient null item preserves last non-null context
  const acrossNull = reconcileItemHeadContext(headAdvance.nextContext, undefined, undefined);
  assert.deepEqual(acrossNull, {
    nextContext: { itemId: 'pr-1', headSha: 'bbbb2222' },
    itemChanged: false,
    headChangedOnSameItem: false,
    clearDrafts: false,
    clearDiffStaleInfo: false,
  });

  // Switching to another item after null clears BOTH drafts and diffStaleInfo
  const nextItem = reconcileItemHeadContext(acrossNull.nextContext, 'pr-2', 'cccc3333');
  assert.deepEqual(nextItem, {
    nextContext: { itemId: 'pr-2', headSha: 'cccc3333' },
    itemChanged: true,
    headChangedOnSameItem: false,
    clearDrafts: true,
    clearDiffStaleInfo: true,
  });

  // Same-item head advance across a transient null item clears drafts without clobbering diffStaleInfo
  const nullAgain = reconcileItemHeadContext(nextItem.nextContext, undefined, undefined);
  const sameItemNewHead = reconcileItemHeadContext(nullAgain.nextContext, 'pr-2', 'dddd4444');
  assert.deepEqual(sameItemNewHead, {
    nextContext: { itemId: 'pr-2', headSha: 'dddd4444' },
    itemChanged: false,
    headChangedOnSameItem: true,
    clearDrafts: true,
    clearDiffStaleInfo: false,
  });
});
