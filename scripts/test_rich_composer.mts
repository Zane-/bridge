import assert from 'node:assert/strict';
import test from 'node:test';

import {
  applyPlainTextEdit,
  applyPlainTextEditWithCaret,
  buildRichRenderRuns,
  emptyRichDoc,
  getActiveFormatState,
  parseMarkdownToRichDoc,
  resolveActiveMarksOnSelectionChange,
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

test('iOS character-by-character typing with active code/bold/italic never shuffles marks', () => {
  let doc = emptyRichDoc();
  let marks = new Set<RichMark>();
  let sel = { start: 0, end: 0 };

  // Enable code + italic at empty caret
  ({ doc, activeMarks: marks } = toggleRichMark(doc, 0, 0, marks, 'code'));
  ({ doc, activeMarks: marks } = toggleRichMark(doc, 0, 0, marks, 'italic'));

  const typed = 'Nznsndnsndahihowkwjsnbbs djsmd';
  for (let i = 0; i < typed.length; i += 1) {
    const nextText = doc.text + typed[i];
    // Simulate iOS UITextView firing onChange followed immediately by onSelectionChange in same batch
    const { doc: nextDoc, caret } = applyPlainTextEditWithCaret(doc, nextText, marks, sel);
    doc = nextDoc;
    const afterSel = { start: caret, end: caret };
    marks = resolveActiveMarksOnSelectionChange({
      doc,
      prevSelection: afterSel,
      nextSelection: afterSel,
      activeMarks: marks,
      preserveActiveMarks: true,
    });
    sel = afterSel;
  }

  // Every single character must carry uniform code + italic with zero fragmentation
  assert.equal(doc.text, typed);
  assert.deepEqual(doc.spans, [
    { start: 0, end: typed.length, mark: 'italic' },
    { start: 0, end: typed.length, mark: 'code' },
  ]);
  assert.equal(marks.has('code'), true);
  assert.equal(marks.has('italic'), true);

  // Toggle code off at collapsed caret, then verify refocus selection echo keeps code OFF
  ({ doc, activeMarks: marks } = toggleRichMark(doc, sel.start, sel.end, marks, 'code'));
  assert.equal(marks.has('code'), false);
  marks = resolveActiveMarksOnSelectionChange({
    doc,
    prevSelection: sel,
    nextSelection: sel,
    activeMarks: marks,
    preserveActiveMarks: false,
  });
  assert.equal(marks.has('code'), false);
  assert.equal(marks.has('italic'), true);

  // Typing more characters applies ONLY italic, no code bleed
  const suffix = ' ok';
  for (const ch of suffix) {
    const { doc: nextDoc, caret } = applyPlainTextEditWithCaret(doc, doc.text + ch, marks, sel);
    doc = nextDoc;
    sel = { start: caret, end: caret };
  }
  assert.deepEqual(doc.spans, [
    { start: 0, end: typed.length + suffix.length, mark: 'italic' },
    { start: 0, end: typed.length, mark: 'code' },
  ]);
});

test('onSelectionChange arriving ahead of onChangeText preserves active marks', () => {
  const doc = emptyRichDoc();
  const marks = new Set<RichMark>(['bold']);
  const nextMarks = resolveActiveMarksOnSelectionChange({
    doc,
    prevSelection: { start: 0, end: 0 },
    nextSelection: { start: 1, end: 1 },
    activeMarks: marks,
    preserveActiveMarks: false,
  });
  assert.equal(nextMarks.has('bold'), true);
});

test('repeated-character insertion and backspace use prevSelection caret hint cleanly', () => {
  // "**a**a" with caret at index 1 (between bold 'a' and plain 'a')
  let doc = parseMarkdownToRichDoc('**a**a');
  const boldMarks = new Set<RichMark>(['bold']);

  const inserted = applyPlainTextEditWithCaret(doc, 'aaa', boldMarks, { start: 1, end: 1 });
  assert.equal(inserted.caret, 2);
  assert.equal(serializeRichDocToMarkdown(inserted.doc), '**aa**a');

  // Backspace from caret at 2 deletes the second bold 'a', not the trailing plain 'a'
  const deleted = applyPlainTextEditWithCaret(inserted.doc, 'aa', boldMarks, { start: 2, end: 2 });
  assert.equal(deleted.caret, 1);
  assert.equal(serializeRichDocToMarkdown(deleted.doc), '**a**a');
});

test('genuine caret tap into another formatted span syncs activeMarks accurately', () => {
  const doc = parseMarkdownToRichDoc('plain **bold** end');
  const synced = resolveActiveMarksOnSelectionChange({
    doc,
    prevSelection: { start: doc.text.length, end: doc.text.length },
    nextSelection: { start: 8, end: 8 },
    activeMarks: new Set(),
    preserveActiveMarks: false,
  });
  assert.equal(synced.has('bold'), true);
  assert.equal(synced.has('code'), false);
});
