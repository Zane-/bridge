import assert from 'node:assert/strict';
import test from 'node:test';

import {
  createSingleLineSelection,
  extendSelectionInHunk,
  extractSelectionSnippet,
  findLineIndexAtY,
  formatSelectionRef,
  indexInlineCommentsForFile,
  isLineInSelection,
  matchLineRangeKeysInFile,
  parseLeadingInlineComment,
  selectionLineCount,
  setSelectionRangeInHunk,
  stepSelectionEnd,
} from '../app/src/lib/diff-selection.ts';
import {
  countActiveDiffViewOverrides,
  defaultDiffViewPrefs,
  diffFontMetrics,
  isGeneratedOrLockFile,
  parseDiffViewPrefs,
} from '../app/src/lib/diff-view-prefs.ts';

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

test('findLineIndexAtY hit-tests exact rows, clamps edges, and bridges gaps over inline cards', () => {
  const bounds = [
    { lineIdx: 0, top: 0, bottom: 20 },
    { lineIdx: 1, top: 20, bottom: 40 },
    { lineIdx: 2, top: 40, bottom: 76 }, // wrapped multi-line row
    // gap from 76..160 (e.g. inline comment card)
    { lineIdx: 3, top: 160, bottom: 180 },
    { lineIdx: 4, top: 180, bottom: 200 },
  ];

  assert.equal(findLineIndexAtY([], 50), null);
  assert.equal(findLineIndexAtY(bounds, -15), 0);
  assert.equal(findLineIndexAtY(bounds, 0), 0);
  assert.equal(findLineIndexAtY(bounds, 25), 1);
  assert.equal(findLineIndexAtY(bounds, 62), 2);
  // Inside gap closer to line 2 vs line 3
  assert.equal(findLineIndexAtY(bounds, 90), 2);
  assert.equal(findLineIndexAtY(bounds, 150), 3);
  assert.equal(findLineIndexAtY(bounds, 500), 4);
});

test('setSelectionRangeInHunk handles downward and upward drags cleanly', () => {
  const down = setSelectionRangeInHunk(SAMPLE_FILE.path, 0, SAMPLE_HUNK, 2, 4);
  assert.equal(down.startLineIdx, 2);
  assert.equal(down.endLineIdx, 4);
  assert.equal(formatSelectionRef(down), 'app/src/screens/item-detail-screen.tsx:11-13');

  const up = setSelectionRangeInHunk(SAMPLE_FILE.path, 0, SAMPLE_HUNK, 4, 2);
  assert.equal(up.startLineIdx, 2);
  assert.equal(up.endLineIdx, 4);
  assert.equal(up.anchorLineIdx, 4);
  assert.equal(formatSelectionRef(up), 'app/src/screens/item-detail-screen.tsx:11-13');
});

test('diff view prefs parse safely, count overrides, classify generated files, and scale fonts', () => {
  const defaults = defaultDiffViewPrefs(true);
  assert.equal(defaults.wrapLines, true);
  assert.equal(defaults.showInlineComments, true);
  assert.equal(countActiveDiffViewOverrides(defaults, defaults), 0);

  const parsed = parseDiffViewPrefs(
    JSON.stringify({
      wrapLines: false,
      showInlineComments: false,
      changesOnly: true,
      fontSize: 'lg',
    }),
    defaults,
  );
  assert.equal(parsed.wrapLines, false);
  assert.equal(parsed.showInlineComments, false);
  assert.equal(parsed.changesOnly, true);
  assert.equal(parsed.showLineNumbers, true);
  assert.equal(parsed.fontSize, 'lg');
  assert.equal(countActiveDiffViewOverrides(parsed, defaults), 4);

  // Corrupt JSON safely falls back to defaults
  assert.deepEqual(parseDiffViewPrefs('{bad json', defaults), defaults);

  assert.equal(isGeneratedOrLockFile('app/dist/_expo/static/js/web/entry-abc.js'), true);
  assert.equal(isGeneratedOrLockFile('Cargo.lock'), true);
  assert.equal(isGeneratedOrLockFile('app/package-lock.json'), true);
  assert.equal(isGeneratedOrLockFile('app/src/components/pr-diff-viewer.tsx'), false);

  assert.ok(diffFontMetrics('sm').codeSize < diffFontMetrics('md').codeSize);
  assert.ok(diffFontMetrics('md').codeSize < diffFontMetrics('lg').codeSize);
});
