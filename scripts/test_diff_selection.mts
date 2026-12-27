import assert from 'node:assert/strict';
import test from 'node:test';

import {
  createSingleLineSelection,
  extendSelectionInHunk,
  extractSelectionSnippet,
  formatSelectionRef,
  indexInlineCommentsForFile,
  isLineInSelection,
  matchLineRangeKeysInFile,
  parseLeadingInlineComment,
  selectionLineCount,
  stepSelectionEnd,
} from '../app/src/lib/diff-selection.ts';

const SAMPLE_HUNK = {
  header: '@@ -10,4 +10,6 @@',
  lines: [
    { kind: 'context' as const, old_line: 10, new_line: 10, text: 'function foo() {' },
    { kind: 'del' as const, old_line: 11, new_line: null, text: '  return 1;' },
    { kind: 'add' as const, old_line: null, new_line: 11, text: '  const a = 2;' },
    { kind: 'add' as const, old_line: null, new_line: 12, text: '  const b = 3;' },
    { kind: 'add' as const, old_line: null, new_line: 13, text: '  return a + b;' },
    { kind: 'context' as const, old_line: 12, new_line: 14, text: '}' },
  ],
};

const SAMPLE_FILE = {
  path: 'app/src/screens/item-detail-screen.tsx',
  old_path: null,
  status: 'modified' as const,
  additions: 3,
  deletions: 1,
  binary: false,
  truncated: false,
  hunks: [SAMPLE_HUNK],
};

test('multi-line selection extends, steps, formats ref, and extracts snippet cleanly', () => {
  const single = createSingleLineSelection(SAMPLE_FILE.path, 0, 2, 11);
  assert.equal(formatSelectionRef(single), 'app/src/screens/item-detail-screen.tsx:11');
  assert.equal(selectionLineCount(single), 1);

  const extended = extendSelectionInHunk(single, SAMPLE_HUNK, 4);
  assert.equal(formatSelectionRef(extended), 'app/src/screens/item-detail-screen.tsx:11-13');
  assert.equal(selectionLineCount(extended), 3);
  assert.equal(isLineInSelection(extended, SAMPLE_FILE.path, 0, 2), true);
  assert.equal(isLineInSelection(extended, SAMPLE_FILE.path, 0, 3), true);
  assert.equal(isLineInSelection(extended, SAMPLE_FILE.path, 0, 4), true);
  assert.equal(isLineInSelection(extended, SAMPLE_FILE.path, 0, 5), false);

  const steppedUp = stepSelectionEnd(extended, SAMPLE_HUNK, 1);
  assert.equal(formatSelectionRef(steppedUp), 'app/src/screens/item-detail-screen.tsx:11-14');

  const steppedDown = stepSelectionEnd(steppedUp, SAMPLE_HUNK, -1);
  assert.equal(formatSelectionRef(steppedDown), 'app/src/screens/item-detail-screen.tsx:11-13');

  const snippet = extractSelectionSnippet(SAMPLE_HUNK, extended);
  assert.equal(snippet, '+  const a = 2;\n+  const b = 3;\n+  return a + b;');
});

test('parseLeadingInlineComment and indexInlineCommentsForFile highlight full range and anchor below end line', () => {
  const parsed = parseLeadingInlineComment(
    '`app/src/screens/item-detail-screen.tsx:11-13` Can we extract this calculation?',
  );
  assert.deepEqual(parsed, {
    path: 'app/src/screens/item-detail-screen.tsx',
    startLine: 11,
    endLine: 13,
    fileLine: 'app/src/screens/item-detail-screen.tsx:11-13',
    commentBody: 'Can we extract this calculation?',
  });

  const matched = matchLineRangeKeysInFile(SAMPLE_FILE, 11, 13);
  assert.deepEqual(matched.keys, ['0:2', '0:3', '0:4']);
  assert.equal(matched.anchorKey, '0:4');

  const indexed = indexInlineCommentsForFile(SAMPLE_FILE, [
    {
      seq: 77,
      project_slug: 'bridge',
      channel: 'item:1',
      author_id: 'zane',
      author_display: 'zane',
      author_role: 'admin',
      body: '`app/src/screens/item-detail-screen.tsx:11-13` Nice cleanup here!',
      created_at: '2026-12-27T20:00:00Z',
    } as never,
    {
      seq: 78,
      project_slug: 'bridge',
      channel: 'item:1',
      author_id: 'neon-mac',
      body: 'General comment without file ref',
      created_at: '2026-12-27T20:01:00Z',
    } as never,
  ]);

  assert.equal(indexed.totalCount, 1);
  assert.deepEqual(Object.keys(indexed.highlightedLineKeys).sort(), ['0:2', '0:3', '0:4']);
  assert.equal(indexed.byLineKey['0:4']?.length, 1);
  assert.equal(indexed.byLineKey['0:4']?.[0]?.body, 'Nice cleanup here!');
});
