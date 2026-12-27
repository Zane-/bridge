import assert from 'node:assert/strict';
import test from 'node:test';

import {
  findNearestNewLineInHunk,
  formatDraftSummaryWithRemovedLine,
  indexDraftFindingsForFile,
  resolveDiffLineDraftTarget,
} from '../app/src/lib/diff-anchors.ts';
import type { DiffFile, DiffHunk } from '../app/src/types/bridge.ts';

function makeModifiedFile(hunks: DiffHunk[], status: DiffFile['status'] = 'modified'): DiffFile {
  return {
    path: 'app/src/example.ts',
    status,
    additions: 1,
    deletions: 2,
    binary: false,
    hunks,
  };
}

test('resolveDiffLineDraftTarget uses new_line for added/context lines and old_line for deleted files', () => {
  const hunk: DiffHunk = {
    header: '@@ -10,3 +10,3 @@',
    old_start: 10,
    old_count: 3,
    new_start: 10,
    new_count: 3,
    lines: [
      { kind: 'context', old_line: 10, new_line: 10, text: 'const a = 1;' },
      { kind: 'del', old_line: 11, new_line: null, text: 'const b = 2;' },
      { kind: 'add', old_line: null, new_line: 11, text: 'const b = 3;' },
    ],
  };

  const modified = makeModifiedFile([hunk], 'modified');
  assert.deepEqual(resolveDiffLineDraftTarget(modified, 0, 0), {
    fileLine: 'app/src/example.ts:10',
    lineNumber: 10,
    removedOldLine: null,
  });
  assert.deepEqual(resolveDiffLineDraftTarget(modified, 0, 2), {
    fileLine: 'app/src/example.ts:11',
    lineNumber: 11,
    removedOldLine: null,
  });

  const deletedFile = makeModifiedFile(
    [
      {
        header: '@@ -42,1 +0,0 @@',
        old_start: 42,
        old_count: 1,
        new_start: 0,
        new_count: 0,
        lines: [{ kind: 'del', old_line: 42, new_line: null, text: 'gone();' }],
      },
    ],
    'deleted',
  );
  assert.deepEqual(resolveDiffLineDraftTarget(deletedFile, 0, 0), {
    fileLine: 'app/src/example.ts:42',
    lineNumber: 42,
    removedOldLine: null,
  });
});

test('resolveDiffLineDraftTarget never serializes raw old_line for deleted lines in modified files', () => {
  const hunkWithFollowingNew: DiffHunk = {
    header: '@@ -40,4 +38,3 @@',
    old_start: 40,
    old_count: 4,
    new_start: 38,
    new_count: 3,
    lines: [
      { kind: 'context', old_line: 40, new_line: 38, text: 'start();' },
      { kind: 'del', old_line: 41, new_line: null, text: 'oldA();' },
      { kind: 'del', old_line: 42, new_line: null, text: 'oldB();' },
      { kind: 'add', old_line: null, new_line: 39, text: 'replacement();' },
    ],
  };
  const file = makeModifiedFile([hunkWithFollowingNew], 'modified');

  assert.equal(findNearestNewLineInHunk(hunkWithFollowingNew, 2), 39);
  assert.deepEqual(resolveDiffLineDraftTarget(file, 0, 2), {
    fileLine: 'app/src/example.ts:39',
    lineNumber: 39,
    removedOldLine: 42,
  });

  // Trailing deletion falls back to nearest preceding new_line
  const hunkWithPrecedingOnly: DiffHunk = {
    header: '@@ -50,2 +48,1 @@',
    old_start: 50,
    old_count: 2,
    new_start: 48,
    new_count: 1,
    lines: [
      { kind: 'context', old_line: 50, new_line: 48, text: 'keep();' },
      { kind: 'del', old_line: 51, new_line: null, text: 'drop();' },
    ],
  };
  const file2 = makeModifiedFile([hunkWithPrecedingOnly], 'modified');
  assert.deepEqual(resolveDiffLineDraftTarget(file2, 0, 1), {
    fileLine: 'app/src/example.ts:48',
    lineNumber: 48,
    removedOldLine: 51,
  });

  // Pure deletion hunk in a modified/renamed file falls back to file path only
  const pureDeleteHunk: DiffHunk = {
    header: '@@ -60,1 +55,0 @@',
    old_start: 60,
    old_count: 1,
    new_start: 55,
    new_count: 0,
    lines: [{ kind: 'del', old_line: 60, new_line: null, text: 'removed();' }],
  };
  const renamed = makeModifiedFile([pureDeleteHunk], 'renamed');
  assert.deepEqual(resolveDiffLineDraftTarget(renamed, 0, 0), {
    fileLine: 'app/src/example.ts',
    lineNumber: null,
    removedOldLine: 60,
  });
});

test('formatDraftSummaryWithRemovedLine appends once without duplicating or partial-line false matches', () => {
  assert.equal(
    formatDraftSummaryWithRemovedLine('Check side effects', 42),
    'Check side effects (removed old L42)',
  );
  assert.equal(
    formatDraftSummaryWithRemovedLine('Check side effects (removed old L42)', 42),
    'Check side effects (removed old L42)',
  );
  assert.equal(
    formatDraftSummaryWithRemovedLine('Compare with removed old L420', 42),
    'Compare with removed old L420 (removed old L42)',
  );
  assert.equal(formatDraftSummaryWithRemovedLine('  Keep as-is  ', null), 'Keep as-is');
});

test('indexDraftFindingsForFile prefers exact anchorLineKey for deleted lines and falls back to file_line', () => {
  const file = makeModifiedFile(
    [
      {
        header: '@@ -40,4 +40,3 @@',
        old_start: 40,
        old_count: 4,
        new_start: 40,
        new_count: 3,
        lines: [
          { kind: 'context', old_line: 40, new_line: 40, text: 'top();' },
          { kind: 'del', old_line: 41, new_line: null, text: 'removed();' },
          { kind: 'add', old_line: null, new_line: 41, text: 'added();' },
          { kind: 'context', old_line: 42, new_line: 42, text: 'bottom();' },
        ],
      },
    ],
    'modified',
  );

  const pinnedToDeletedRow = {
    id: 'd1',
    file_line: 'app/src/example.ts:41',
    anchorFilePath: 'b/app/src/example.ts',
    anchorLineKey: '0:1',
  };
  const manualOrEdited = {
    id: 'd2',
    file_line: 'app/src/example.ts:42',
  };
  const outOfBoundsAnchor = {
    id: 'd3',
    file_line: 'app/src/example.ts:42',
    anchorFilePath: 'app/src/example.ts',
    anchorLineKey: '9:9',
  };

  const indexed = indexDraftFindingsForFile(file, [
    pinnedToDeletedRow,
    manualOrEdited,
    outOfBoundsAnchor,
  ]);

  assert.deepEqual(
    indexed['0:1']?.map((d) => d.id),
    ['d1'],
  );
  assert.equal(indexed['0:2'], undefined);
  assert.deepEqual(
    indexed['0:3']?.map((d) => d.id),
    ['d2', 'd3'],
  );
});
