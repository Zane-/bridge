/**
 * Pure inline WYSIWYG rich-text document model for Bridge's composer.
 *
 * Keeps the editable plain text completely free of raw Markdown delimiters (`**`, `*`, `` ` ``, `> `)
 * while tracking inline spans (`bold`, `italic`, `code`) and quoted line indices, then serializes
 * cleanly to standard Markdown when sending to the Hub, agents, and Discord.
 */

export type RichMark = 'bold' | 'italic' | 'code';

export interface RichSpan {
  start: number;
  end: number;
  mark: RichMark;
}

export interface RichDoc {
  text: string;
  spans: RichSpan[];
  quotedLines: number[];
}

export interface RichRenderRun {
  text: string;
  bold: boolean;
  italic: boolean;
  code: boolean;
  mention: boolean;
  quoted: boolean;
  lineIndex: number;
}

export interface ActiveFormatState {
  bold: boolean;
  italic: boolean;
  code: boolean;
  quote: boolean;
}

export interface TextSelection {
  start: number;
  end: number;
}

export interface PlainTextEditResult {
  doc: RichDoc;
  caret: number;
}

export interface SelectionSyncParams {
  doc: RichDoc;
  prevSelection: TextSelection;
  nextSelection: TextSelection;
  activeMarks: ReadonlySet<RichMark>;
  /** True when `nextSelection` is an expected echo right after an edit or mark toggle. */
  preserveActiveMarks: boolean;
}

const MARK_ORDER: Record<RichMark, number> = {
  bold: 0,
  italic: 1,
  code: 2,
};

export function emptyRichDoc(): RichDoc {
  return { text: '', spans: [], quotedLines: [] };
}

export function normalizeSpans(spans: readonly RichSpan[], textLen: number): RichSpan[] {
  if (textLen <= 0 || spans.length === 0) return [];
  const byMark: Record<RichMark, RichSpan[]> = { bold: [], italic: [], code: [] };
  for (const s of spans) {
    const start = Math.max(0, Math.min(textLen, s.start));
    const end = Math.max(0, Math.min(textLen, s.end));
    if (end <= start) continue;
    byMark[s.mark].push({ start, end, mark: s.mark });
  }

  const out: RichSpan[] = [];
  for (const mark of ['bold', 'italic', 'code'] as const) {
    const list = byMark[mark];
    if (list.length === 0) continue;
    list.sort((a, b) => a.start - b.start || a.end - b.end);
    let cur = list[0];
    for (let i = 1; i < list.length; i += 1) {
      const next = list[i];
      if (next.start <= cur.end) {
        cur = { start: cur.start, end: Math.max(cur.end, next.end), mark };
      } else {
        out.push(cur);
        cur = next;
      }
    }
    out.push(cur);
  }

  out.sort((a, b) => a.start - b.start || MARK_ORDER[a.mark] - MARK_ORDER[b.mark]);
  return out;
}

export function normalizeQuotedLines(lines: readonly number[], lineCount: number): number[] {
  if (lineCount <= 0 || lines.length === 0) return [];
  const set = new Set<number>();
  for (const idx of lines) {
    if (Number.isInteger(idx) && idx >= 0 && idx < lineCount) {
      set.add(idx);
    }
  }
  return Array.from(set).sort((a, b) => a - b);
}

export function getLineIndexAtOffset(text: string, offset: number): number {
  const clamped = Math.max(0, Math.min(text.length, offset));
  let line = 0;
  for (let i = 0; i < clamped; i += 1) {
    if (text.charCodeAt(i) === 10) line += 1;
  }
  return line;
}

function getLineBounds(text: string): { start: number; end: number }[] {
  const lines = text.split('\n');
  const bounds: { start: number; end: number }[] = [];
  let cursor = 0;
  for (let i = 0; i < lines.length; i += 1) {
    const len = lines[i].length;
    bounds.push({ start: cursor, end: cursor + len });
    cursor += len + 1;
  }
  return bounds;
}

function countNewlines(s: string): number {
  let count = 0;
  for (let i = 0; i < s.length; i += 1) {
    if (s.charCodeAt(i) === 10) count += 1;
  }
  return count;
}

/**
 * Computes the minimal single-range plain-text edit (using optional previous/next caret hints to
 * disambiguate repeated characters), updates all rich spans and quoted line indices, and returns
 * both the updated document and the exact post-edit caret offset.
 */
export function applyPlainTextEditWithCaret(
  doc: RichDoc,
  nextText: string,
  activeMarks: ReadonlySet<RichMark>,
  prevSelection?: TextSelection,
  nextSelection?: TextSelection,
): PlainTextEditResult {
  const prevText = doc.text;
  if (nextText === prevText) {
    const caret = nextSelection
      ? Math.max(0, Math.min(nextText.length, nextSelection.end))
      : prevSelection
        ? Math.max(0, Math.min(nextText.length, prevSelection.end))
        : nextText.length;
    return { doc, caret };
  }
  if (nextText.length === 0) {
    return { doc: emptyRichDoc(), caret: 0 };
  }

  // Compute maximum common prefix & suffix (independently first so repeated characters can be
  // anchored cleanly at the real caret position).
  const minLen = Math.min(prevText.length, nextText.length);
  let maxPrefix = 0;
  while (maxPrefix < minLen && prevText.charCodeAt(maxPrefix) === nextText.charCodeAt(maxPrefix)) {
    maxPrefix += 1;
  }
  let maxSuffix = 0;
  while (
    maxSuffix < minLen &&
    prevText.charCodeAt(prevText.length - 1 - maxSuffix) ===
      nextText.charCodeAt(nextText.length - 1 - maxSuffix)
  ) {
    maxSuffix += 1;
  }

  let prefix: number;
  let suffix: number;
  if (maxPrefix + maxSuffix <= minLen) {
    prefix = maxPrefix;
    suffix = maxSuffix;
  } else {
    // Pure insertion or pure deletion inside a run of identical characters.
    const minPrefix = minLen - maxSuffix;
    let hint = maxPrefix;
    if (nextText.length > prevText.length) {
      const ins = nextText.length - prevText.length;
      if (nextSelection) {
        hint = nextSelection.start - ins;
      } else if (prevSelection) {
        hint = Math.min(prevSelection.start, prevSelection.end);
      }
    } else {
      const del = prevText.length - nextText.length;
      if (nextSelection) {
        hint = Math.min(nextSelection.start, nextSelection.end);
      } else if (prevSelection) {
        const s = Math.min(prevSelection.start, prevSelection.end);
        const e = Math.max(prevSelection.start, prevSelection.end);
        hint = e > s ? s : s - del;
      }
    }
    prefix = Math.max(minPrefix, Math.min(maxPrefix, hint));
    suffix = minLen - prefix;
  }

  const editStart = prefix;
  const deletedLen = prevText.length - prefix - suffix;
  const insertedLen = nextText.length - prefix - suffix;
  const editOldEnd = editStart + deletedLen;
  const delta = insertedLen - deletedLen;

  // Shift / adjust existing spans
  const nextSpans: RichSpan[] = [];
  for (const span of doc.spans) {
    if (span.end <= editStart) {
      // Completely before edit (insertion right at end is handled by activeMarks)
      nextSpans.push(span);
    } else if (span.start >= editOldEnd) {
      // Completely after edit
      nextSpans.push({
        start: span.start + delta,
        end: span.end + delta,
        mark: span.mark,
      });
    } else {
      // Overlaps edited range: keep untouched parts before & after the deleted slice
      const newStart = span.start < editStart ? span.start : editStart + insertedLen;
      const newEnd = span.end > editOldEnd ? span.end + delta : editStart;
      // If edit was strictly inside this span and inserted text, preserve continuity if mark is active
      if (span.start < editStart && span.end > editOldEnd) {
        if (insertedLen > 0 && activeMarks.has(span.mark)) {
          nextSpans.push({ start: span.start, end: span.end + delta, mark: span.mark });
        } else {
          if (editStart > span.start) {
            nextSpans.push({ start: span.start, end: editStart, mark: span.mark });
          }
          const rightStart = editStart + insertedLen;
          const rightEnd = span.end + delta;
          if (rightEnd > rightStart) {
            nextSpans.push({ start: rightStart, end: rightEnd, mark: span.mark });
          }
        }
      } else if (newEnd > newStart) {
        nextSpans.push({ start: newStart, end: newEnd, mark: span.mark });
      }
    }
  }

  // Apply active typing marks to newly inserted text
  if (insertedLen > 0 && activeMarks.size > 0) {
    for (const mark of activeMarks) {
      nextSpans.push({ start: editStart, end: editStart + insertedLen, mark });
    }
  }

  // Update quoted line indices cleanly
  const prevLineCount = countNewlines(prevText) + 1;
  const nextLineCount = countNewlines(nextText) + 1;
  const prevQuoted = new Set(normalizeQuotedLines(doc.quotedLines, prevLineCount));
  const nextQuoted = new Set<number>();

  if (prevQuoted.size > 0) {
    const startLine = getLineIndexAtOffset(prevText, editStart);
    const deletedSlice = prevText.slice(editStart, editOldEnd);
    const insertedSlice = nextText.slice(editStart, editStart + insertedLen);
    const deletedLines = countNewlines(deletedSlice);
    const insertedLines = countNewlines(insertedSlice);
    const lineDelta = insertedLines - deletedLines;

    const prevBounds = getLineBounds(prevText);
    const startLineWasEmpty =
      prevBounds[startLine] && prevBounds[startLine].end === prevBounds[startLine].start;

    for (const qLine of prevQuoted) {
      if (qLine < startLine) {
        nextQuoted.add(qLine);
      } else if (qLine === startLine) {
        // Pressing Enter on an empty quoted line cleanly exits quote mode!
        if (deletedLen === 0 && insertedSlice === '\n' && startLineWasEmpty) {
          continue;
        }
        nextQuoted.add(qLine);
        if (insertedLines > 0) {
          for (let k = 1; k <= insertedLines; k += 1) {
            nextQuoted.add(startLine + k);
          }
        }
      } else if (qLine > startLine + deletedLines) {
        nextQuoted.add(qLine + lineDelta);
      }
    }
  }

  return {
    doc: {
      text: nextText,
      spans: normalizeSpans(nextSpans, nextText.length),
      quotedLines: normalizeQuotedLines(Array.from(nextQuoted), nextLineCount),
    },
    caret: editStart + insertedLen,
  };
}

/**
 * Computes the minimal single-range plain-text edit and shifts/updates all rich spans
 * and quoted line indices accordingly.
 */
export function applyPlainTextEdit(
  doc: RichDoc,
  nextText: string,
  activeMarks: ReadonlySet<RichMark>,
  prevSelection?: TextSelection,
  nextSelection?: TextSelection,
): RichDoc {
  return applyPlainTextEditWithCaret(doc, nextText, activeMarks, prevSelection, nextSelection).doc;
}

function isRangeFullyCoveredByMark(
  spans: readonly RichSpan[],
  start: number,
  end: number,
  mark: RichMark,
): boolean {
  if (end <= start) return false;
  let covered = start;
  for (const s of spans) {
    if (s.mark !== mark) continue;
    if (s.end <= covered) continue;
    if (s.start > covered) return false;
    covered = Math.max(covered, s.end);
    if (covered >= end) return true;
  }
  return covered >= end;
}

export function syncActiveMarksForSelection(
  doc: RichDoc,
  start: number,
  end: number,
): Set<RichMark> {
  const s = Math.max(0, Math.min(doc.text.length, Math.min(start, end)));
  const e = Math.max(0, Math.min(doc.text.length, Math.max(start, end)));
  const out = new Set<RichMark>();
  if (s === e) {
    // At collapsed caret: inherit marks from the character immediately before the caret
    // (or inside a span covering the caret).
    if (s === 0) return out;
    for (const span of doc.spans) {
      if (s > span.start && s <= span.end) {
        out.add(span.mark);
      }
    }
    return out;
  }
  for (const mark of ['bold', 'italic', 'code'] as const) {
    if (isRangeFullyCoveredByMark(doc.spans, s, e, mark)) {
      out.add(mark);
    }
  }
  return out;
}

/**
 * Resolves the active typing marks after a native or DOM `onSelectionChange` callback without
 * clobbering user-toggled marks during iOS `UITextView` same-batch edit/selection echoes or
 * focus restorations.
 */
export function resolveActiveMarksOnSelectionChange({
  doc,
  prevSelection,
  nextSelection,
  activeMarks,
  preserveActiveMarks,
}: SelectionSyncParams): Set<RichMark> {
  const isRange = nextSelection.start !== nextSelection.end;
  if (isRange) {
    return syncActiveMarksForSelection(doc, nextSelection.start, nextSelection.end);
  }
  // If native reported a caret past the current doc length, onSelectionChange arrived ahead of
  // onChangeText — never overwrite active typing marks against stale text.
  if (nextSelection.start > doc.text.length) {
    return new Set(activeMarks);
  }
  // Preserve explicit typing marks when the selection change is an echo from typing/toggling or
  // when the collapsed caret did not actually move.
  if (
    preserveActiveMarks ||
    (nextSelection.start === prevSelection.start && nextSelection.end === prevSelection.end)
  ) {
    return new Set(activeMarks);
  }
  return syncActiveMarksForSelection(doc, nextSelection.start, nextSelection.end);
}

export function getActiveFormatState(
  doc: RichDoc,
  start: number,
  end: number,
  activeMarks: ReadonlySet<RichMark>,
): ActiveFormatState {
  const s = Math.max(0, Math.min(doc.text.length, Math.min(start, end)));
  const e = Math.max(0, Math.min(doc.text.length, Math.max(start, end)));
  const startLine = getLineIndexAtOffset(doc.text, s);
  const endLine = getLineIndexAtOffset(doc.text, e);
  const quotedSet = new Set(doc.quotedLines);
  let allQuoted = true;
  for (let l = startLine; l <= endLine; l += 1) {
    if (!quotedSet.has(l)) {
      allQuoted = false;
      break;
    }
  }

  if (s === e) {
    return {
      bold: activeMarks.has('bold'),
      italic: activeMarks.has('italic'),
      code: activeMarks.has('code'),
      quote: allQuoted,
    };
  }
  return {
    bold: isRangeFullyCoveredByMark(doc.spans, s, e, 'bold'),
    italic: isRangeFullyCoveredByMark(doc.spans, s, e, 'italic'),
    code: isRangeFullyCoveredByMark(doc.spans, s, e, 'code'),
    quote: allQuoted,
  };
}

export function toggleRichMark(
  doc: RichDoc,
  start: number,
  end: number,
  activeMarks: ReadonlySet<RichMark>,
  mark: RichMark,
): { doc: RichDoc; activeMarks: Set<RichMark> } {
  const s = Math.max(0, Math.min(doc.text.length, Math.min(start, end)));
  const e = Math.max(0, Math.min(doc.text.length, Math.max(start, end)));
  const nextMarks = new Set(activeMarks);

  if (s === e) {
    if (nextMarks.has(mark)) nextMarks.delete(mark);
    else nextMarks.add(mark);
    return { doc, activeMarks: nextMarks };
  }

  const covered = isRangeFullyCoveredByMark(doc.spans, s, e, mark);
  const nextSpans: RichSpan[] = [];
  if (covered) {
    // Remove `mark` from [s, e), splitting any overlapping spans cleanly
    for (const span of doc.spans) {
      if (span.mark !== mark || span.end <= s || span.start >= e) {
        nextSpans.push(span);
        continue;
      }
      if (span.start < s) {
        nextSpans.push({ start: span.start, end: s, mark });
      }
      if (span.end > e) {
        nextSpans.push({ start: e, end: span.end, mark });
      }
    }
    nextMarks.delete(mark);
  } else {
    nextSpans.push(...doc.spans, { start: s, end: e, mark });
    nextMarks.add(mark);
  }

  return {
    doc: {
      ...doc,
      spans: normalizeSpans(nextSpans, doc.text.length),
    },
    activeMarks: nextMarks,
  };
}

export function toggleLineQuote(doc: RichDoc, start: number, end: number): RichDoc {
  const s = Math.max(0, Math.min(doc.text.length, Math.min(start, end)));
  const e = Math.max(0, Math.min(doc.text.length, Math.max(start, end)));
  const startLine = getLineIndexAtOffset(doc.text, s);
  const endLine = getLineIndexAtOffset(doc.text, e);
  const lineCount = countNewlines(doc.text) + 1;
  const nextSet = new Set(normalizeQuotedLines(doc.quotedLines, lineCount));

  let allQuoted = true;
  for (let l = startLine; l <= endLine; l += 1) {
    if (!nextSet.has(l)) {
      allQuoted = false;
      break;
    }
  }
  for (let l = startLine; l <= endLine; l += 1) {
    if (allQuoted) nextSet.delete(l);
    else nextSet.add(l);
  }

  return {
    ...doc,
    quotedLines: normalizeQuotedLines(Array.from(nextSet), lineCount),
  };
}

function findMentionRanges(text: string): { start: number; end: number }[] {
  const ranges: { start: number; end: number }[] = [];
  const re = /(^|[\s([{\u2014-])(@[A-Za-z0-9][A-Za-z0-9_.-]{0,63})/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const start = m.index + (m[1]?.length ?? 0);
    const end = start + m[2].length;
    ranges.push({ start, end });
  }
  return ranges;
}

/**
 * Splits a `RichDoc` into non-overlapping visual runs combining bold, italic, code,
 * blockquote lines, and inline `@mention` pills.
 */
export function buildRichRenderRuns(doc: RichDoc): RichRenderRun[] {
  if (!doc.text) return [];
  const text = doc.text;
  const lineBounds = getLineBounds(text);
  const quotedSet = new Set(doc.quotedLines);
  const mentions = findMentionRanges(text);

  const runs: RichRenderRun[] = [];
  for (let lineIdx = 0; lineIdx < lineBounds.length; lineIdx += 1) {
    const { start: lineStart, end: lineEnd } = lineBounds[lineIdx];
    const quoted = quotedSet.has(lineIdx);

    const cuts = new Set<number>([lineStart, lineEnd]);
    for (const s of doc.spans) {
      if (s.end > lineStart && s.start < lineEnd) {
        cuts.add(Math.max(lineStart, s.start));
        cuts.add(Math.min(lineEnd, s.end));
      }
    }
    for (const m of mentions) {
      if (m.end > lineStart && m.start < lineEnd) {
        cuts.add(Math.max(lineStart, m.start));
        cuts.add(Math.min(lineEnd, m.end));
      }
    }

    const sortedCuts = Array.from(cuts).sort((a, b) => a - b);
    for (let i = 0; i < sortedCuts.length - 1; i += 1) {
      const a = sortedCuts[i];
      const b = sortedCuts[i + 1];
      if (b <= a) continue;
      let bold = false;
      let italic = false;
      let code = false;
      for (const s of doc.spans) {
        if (s.start <= a && s.end >= b) {
          if (s.mark === 'bold') bold = true;
          else if (s.mark === 'italic') italic = true;
          else if (s.mark === 'code') code = true;
        }
      }
      const mention =
        !code && mentions.some((m) => m.start <= a && m.end >= b);
      runs.push({
        text: text.slice(a, b),
        bold,
        italic,
        code,
        mention,
        quoted,
        lineIndex: lineIdx,
      });
    }

    if (lineIdx < lineBounds.length - 1) {
      runs.push({
        text: '\n',
        bold: false,
        italic: false,
        code: false,
        mention: false,
        quoted,
        lineIndex: lineIdx,
      });
    }
  }
  return runs;
}

function wrapMarkdownSegment(text: string, bold: boolean, italic: boolean, code: boolean): string {
  if (!text) return '';
  if (code) {
    // Use double backticks if the code itself contains a backtick
    if (text.includes('`')) {
      return `\`\` ${text} \`\``;
    }
    return `\`${text}\``;
  }
  if (!bold && !italic) return text;

  // Keep leading/trailing whitespace outside emphasis markers so CommonMark always renders cleanly.
  const match = /^(\s*)([\s\S]*?)(\s*)$/.exec(text);
  const lead = match?.[1] ?? '';
  const core = match?.[2] ?? '';
  const trail = match?.[3] ?? '';
  if (!core) return text;

  let wrapped = core;
  if (bold && italic) wrapped = `***${wrapped}***`;
  else if (bold) wrapped = `**${wrapped}**`;
  else if (italic) wrapped = `*${wrapped}*`;
  return `${lead}${wrapped}${trail}`;
}

/**
 * Serializes a `RichDoc` back into standard Markdown for sending to the Hub, agents, and Discord.
 */
export function serializeRichDocToMarkdown(doc: RichDoc): string {
  if (!doc.text) return '';
  const lineBounds = getLineBounds(doc.text);
  const quotedSet = new Set(doc.quotedLines);
  const outLines: string[] = [];

  for (let lineIdx = 0; lineIdx < lineBounds.length; lineIdx += 1) {
    const { start: lineStart, end: lineEnd } = lineBounds[lineIdx];
    const cuts = new Set<number>([lineStart, lineEnd]);
    for (const s of doc.spans) {
      if (s.end > lineStart && s.start < lineEnd) {
        cuts.add(Math.max(lineStart, s.start));
        cuts.add(Math.min(lineEnd, s.end));
      }
    }
    const sortedCuts = Array.from(cuts).sort((a, b) => a - b);
    let lineMd = '';
    for (let i = 0; i < sortedCuts.length - 1; i += 1) {
      const a = sortedCuts[i];
      const b = sortedCuts[i + 1];
      if (b <= a) continue;
      let bold = false;
      let italic = false;
      let code = false;
      for (const s of doc.spans) {
        if (s.start <= a && s.end >= b) {
          if (s.mark === 'bold') bold = true;
          else if (s.mark === 'italic') italic = true;
          else if (s.mark === 'code') code = true;
        }
      }
      lineMd += wrapMarkdownSegment(doc.text.slice(a, b), bold, italic, code);
    }
    if (quotedSet.has(lineIdx)) {
      outLines.push(lineMd ? `> ${lineMd}` : '>');
    } else {
      outLines.push(lineMd);
    }
  }

  return outLines.join('\n');
}

/**
 * Parses inline Markdown (`> quotes`, `` `code` ``, `***bold italic***`, `**bold**`, `*italic*`)
 * into a clean `RichDoc` with no visible delimiters (used for external quote inserts & initial sync).
 */
export function parseMarkdownToRichDoc(markdown: string): RichDoc {
  if (!markdown) return emptyRichDoc();
  const rawLines = markdown.split('\n');
  const plainLines: string[] = [];
  const spans: RichSpan[] = [];
  const quotedLines: number[] = [];

  let offset = 0;
  for (let lineIdx = 0; lineIdx < rawLines.length; lineIdx += 1) {
    let line = rawLines[lineIdx];
    const qMatch = /^>\s?(.*)$/.exec(line);
    if (qMatch) {
      quotedLines.push(lineIdx);
      line = qMatch[1];
    }

    let plainLine = '';
    let i = 0;
    while (i < line.length) {
      // Inline code: `...`
      if (line[i] === '`') {
        const end = line.indexOf('`', i + 1);
        if (end > i + 1) {
          const inner = line.slice(i + 1, end);
          const s = offset + plainLine.length;
          plainLine += inner;
          spans.push({ start: s, end: s + inner.length, mark: 'code' });
          i = end + 1;
          continue;
        }
      }
      // Bold + italic: ***...***
      if (line.startsWith('***', i)) {
        const end = line.indexOf('***', i + 3);
        if (end > i + 3) {
          const inner = line.slice(i + 3, end);
          const s = offset + plainLine.length;
          plainLine += inner;
          spans.push({ start: s, end: s + inner.length, mark: 'bold' });
          spans.push({ start: s, end: s + inner.length, mark: 'italic' });
          i = end + 3;
          continue;
        }
      }
      // Bold: **...**
      if (line.startsWith('**', i)) {
        const end = line.indexOf('**', i + 2);
        if (end > i + 2) {
          const inner = line.slice(i + 2, end);
          const s = offset + plainLine.length;
          plainLine += inner;
          spans.push({ start: s, end: s + inner.length, mark: 'bold' });
          i = end + 2;
          continue;
        }
      }
      // Italic: *...*
      if (line[i] === '*' && line[i + 1] !== '*' && line[i + 1] !== ' ') {
        const end = line.indexOf('*', i + 1);
        if (end > i + 1 && line[end - 1] !== ' ') {
          const inner = line.slice(i + 1, end);
          const s = offset + plainLine.length;
          plainLine += inner;
          spans.push({ start: s, end: s + inner.length, mark: 'italic' });
          i = end + 1;
          continue;
        }
      }
      plainLine += line[i];
      i += 1;
    }

    plainLines.push(plainLine);
    offset += plainLine.length + 1;
  }

  const text = plainLines.join('\n');
  return {
    text,
    spans: normalizeSpans(spans, text.length),
    quotedLines: normalizeQuotedLines(quotedLines, plainLines.length),
  };
}
