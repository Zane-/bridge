import assert from 'node:assert/strict';
import test from 'node:test';

import { markdownToSelectablePlainText } from '../app/src/lib/select-text.ts';

test('markdownToSelectablePlainText strips markdown syntax while preserving code, SHAs, and URLs', () => {
  const input = [
    '## Status Update',
    '@opus-mac Reviewed **PR #36** (`418e2031`, `GET /api/items/{id}/diff`) — *approved*!',
    '> Quoted note with ~~old~~ text and [docs](https://example.com/diff)',
    '```rust',
    'let x = **not_bold**;',
    '```',
  ].join('\n');

  const plain = markdownToSelectablePlainText(input);
  assert.equal(
    plain,
    [
      'Status Update',
      '@opus-mac Reviewed PR #36 (418e2031, GET /api/items/{id}/diff) — approved!',
      'Quoted note with old text and docs (https://example.com/diff)',
      'let x = **not_bold**;',
    ].join('\n'),
  );
});
