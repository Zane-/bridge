import assert from 'node:assert/strict';
import test from 'node:test';

import {
  applyPlainTextEdit,
  buildRichRenderRuns,
  emptyRichDoc,
  getActiveFormatState,
  parseMarkdownToRichDoc,
  serializeRichDocToMarkdown,
  syncActiveMarksForSelection,
  toggleLineQuote,
  toggleRichMark,
  type RichDoc,
  type RichMark,
} from '../app/src/lib/rich-composer.ts';

test('toggleRichMark formats selection inline and serializes to Markdown cleanly', () => {
  let doc: RichDoc = { text: 'Hello world from Bridge', spans: [], quotedLines: [] };
  let marks = new Set<RichMark>();

  // Bold "world"
  ({ doc, activeMarks: marks } = toggleRichMark(doc, 6, 11, marks, 'bold'));
  assert.equal(doc.text, 'Hello world from Bridge');
  assert.equal(serializeRichDocToMarkdown(doc), 'Hello **world** from Bridge');

  // Italic + bold overlap on "world"
  ({ doc, activeMarks: marks } = toggleRichMark(doc, 6, 11, marks, 'italic'));
  assert.equal(serializeRichDocToMarkdown(doc), 'Hello ***world*** from Bridge');

  // Untoggle bold -> leaves italic only
  ({ doc, activeMarks: marks } = toggleRichMark(doc, 6, 11, marks, 'bold'));
  assert.equal(serializeRichDocToMarkdown(doc), 'Hello *world* from Bridge');

  // Code on "Bridge"
  ({ doc, activeMarks: marks } = toggleRichMark(doc, 17, 23, marks, 'code'));
  assert.equal(serializeRichDocToMarkdown(doc), 'Hello *world* from `Bridge`');
});

test('typing with active bold mark extends bold cleanly and turning off stops bold', () => {
  let doc = emptyRichDoc();
  let marks = new Set<RichMark>();

  doc = applyPlainTextEdit(doc, 'Check ', marks);
  ({ doc, activeMarks: marks } = toggleRichMark(doc, 6, 6, marks, 'bold'));
  assert.equal(marks.has('bold'), true);

  doc = applyPlainTextEdit(doc, 'Check this', marks);
  assert.equal(serializeRichDocToMarkdown(doc), 'Check **this**');

  ({ doc, activeMarks: marks } = toggleRichMark(doc, 10, 10, marks, 'bold'));
  doc = applyPlainTextEdit(doc, 'Check this out', marks);
  assert.equal(serializeRichDocToMarkdown(doc), 'Check **this** out');
});

test('editing before a formatted span shifts it cleanly without losing style', () => {
  let doc = parseMarkdownToRichDoc('Ship **PR #22** with `tests`');
  assert.equal(doc.text, 'Ship PR #22 with tests');
  doc = applyPlainTextEdit(doc, 'Please ship PR #22 with tests', new Set());
  assert.equal(serializeRichDocToMarkdown(doc), 'Please ship **PR #22** with `tests`');
});

test('toggleLineQuote styles lines without raw > and pressing Enter on empty quote exits', () => {
  let doc: RichDoc = { text: 'First line\nSecond line', spans: [], quotedLines: [] };
  doc = toggleLineQuote(doc, 11, 22);
  assert.deepEqual(doc.quotedLines, [1]);
  assert.equal(serializeRichDocToMarkdown(doc), 'First line\n> Second line');

  // Newline on non-empty quoted line continues quote
  doc = applyPlainTextEdit(doc, 'First line\nSecond line\n', new Set());
  assert.deepEqual(doc.quotedLines, [1, 2]);

  // Pressing Enter on empty quoted line exits quote cleanly
  doc = applyPlainTextEdit(doc, 'First line\nSecond line\n\n', new Set());
  assert.deepEqual(doc.quotedLines, [1]);
});

test('parseMarkdownToRichDoc round-trips quoted message markdown cleanly', () => {
  const input = '> **Tuppence**\n> Verified Runs is live on `main`.';
  const doc = parseMarkdownToRichDoc(input);
  assert.equal(doc.text, 'Tuppence\nVerified Runs is live on main.');
  assert.deepEqual(doc.quotedLines, [0, 1]);
  assert.equal(serializeRichDocToMarkdown(doc), input);

  const runs = buildRichRenderRuns(doc);
  assert.equal(runs[0]?.bold, true);
  assert.equal(runs[0]?.quoted, true);
  assert.equal(runs.some((r) => r.code && r.text === 'main'), true);
});

test('syncActiveMarksForSelection & getActiveFormatState reflect caret position', () => {
  const doc = parseMarkdownToRichDoc('@neon-mac ship **fast**');
  const caretInsideBold = syncActiveMarksForSelection(doc, 17, 17);
  assert.equal(caretInsideBold.has('bold'), true);
  const state = getActiveFormatState(doc, 17, 17, caretInsideBold);
  assert.equal(state.bold, true);
  assert.equal(state.italic, false);
  const runs = buildRichRenderRuns(doc);
  assert.equal(runs[0]?.mention, true);
  assert.equal(runs[0]?.text, '@neon-mac');
});
