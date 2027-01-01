import React, {
  forwardRef,
  useCallback,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
} from 'react';

import {
  buildRichRenderRuns,
  type RichDoc,
  type RichMark,
  type RichRenderRun,
} from '@/lib/rich-composer';
import { useAppTheme } from '@/theme';

export interface WebRichInputHandle {
  focus: () => void;
  setSelection: (start: number, end: number) => void;
}

export interface WebRichInputProps {
  doc: RichDoc;
  selection: { start: number; end: number };
  placeholder: string;
  accessibilityLabel?: string;
  onPlainTextChange: (nextText: string, nextSelection: { start: number; end: number }) => void;
  onSelectionChange: (sel: { start: number; end: number }) => void;
  onShortcutFormat: (mark: RichMark) => void;
  onKeyPress: (e: { nativeEvent: { key?: string; shiftKey?: boolean }; preventDefault: () => void }) => void;
  onFocus?: () => void;
  onBlur?: () => void;
}

/** Phones and tablets, whose on-screen keyboards have no Shift+Return for a newline. */
export function isTouchWeb(): boolean {
  return (
    typeof window !== 'undefined' && Boolean(window.matchMedia?.('(pointer: coarse)').matches)
  );
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
}

function buildEditorHtml(
  doc: RichDoc,
  palette: {
    text: string;
    textSecondary: string;
    accent: string;
    accentSoft: string;
    accentBorder: string;
  },
): string {
  if (!doc.text) return '';
  const runs = buildRichRenderRuns(doc);
  const lineCount = doc.text.split('\n').length;
  const quotedSet = new Set(doc.quotedLines);
  const byLine: RichRenderRun[][] = Array.from({ length: lineCount }, () => []);
  for (const r of runs) {
    if (r.text === '\n') continue;
    byLine[r.lineIndex]?.push(r);
  }

  return byLine
    .map((lineRuns, lineIdx) => {
      const quoted = quotedSet.has(lineIdx);
      const inner =
        lineRuns.length === 0
          ? '<br data-empty="1" />'
          : lineRuns
              .map((run) => {
                let chunk = escapeHtml(run.text);
                if (run.code) {
                  chunk = `<code style="font-family:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;font-size:13px;background:${palette.accentSoft};color:${palette.accent};border:1px solid ${palette.accentBorder};border-radius:5px;padding:1px 5px">${chunk}</code>`;
                } else {
                  if (run.italic) chunk = `<em>${chunk}</em>`;
                  if (run.bold) chunk = `<strong style="font-weight:700">${chunk}</strong>`;
                  if (run.mention) {
                    chunk = `<span data-mention="1" style="color:${palette.accent};background:${palette.accentSoft};border-radius:4px;padding:0 3px;font-weight:600">${chunk}</span>`;
                  }
                }
                return chunk;
              })
              .join('');

      if (quoted) {
        return `<blockquote data-line="${lineIdx}" style="margin:2px 0;padding:1px 0 1px 10px;border-left:3px solid ${palette.accent};color:${palette.textSecondary};background:${palette.accentSoft};border-radius:0 6px 6px 0">${inner}</blockquote>`;
      }
      return `<div data-line="${lineIdx}" style="min-height:21px">${inner}</div>`;
    })
    .join('');
}

function readPlainTextFromDom(root: HTMLElement): string {
  const children = Array.from(root.childNodes);
  if (children.length === 0) return '';

  // If browser inserted direct text nodes outside our line wrappers, walk cleanly.
  const hasBlockWrappers = children.some(
    (n) =>
      n.nodeType === 1 &&
      ((n as HTMLElement).tagName === 'DIV' ||
        (n as HTMLElement).tagName === 'BLOCKQUOTE' ||
        (n as HTMLElement).tagName === 'P'),
  );
  if (!hasBlockWrappers) {
    return (root.textContent ?? '').replace(/\u00A0/g, ' ');
  }

  const lines: string[] = [];
  for (const child of children) {
    if (child.nodeType === 3) {
      lines.push((child.textContent ?? '').replace(/\u00A0/g, ' '));
    } else if (child.nodeType === 1) {
      const el = child as HTMLElement;
      if (el.tagName === 'BR') {
        lines.push('');
      } else {
        const raw = (el.textContent ?? '').replace(/\u00A0/g, ' ');
        lines.push(raw);
      }
    }
  }
  return lines.join('\n');
}

function offsetFromNode(root: HTMLElement, targetNode: Node, targetOffset: number): number {
  let total = 0;
  let found = false;

  const walk = (node: Node, isTopLevelChild: boolean, topIdx: number): void => {
    if (found) return;

    if (isTopLevelChild && topIdx > 0) {
      total += 1; // newline between top-level line blocks
    }

    if (node === targetNode) {
      if (node.nodeType === 3) {
        total += Math.min(targetOffset, (node.textContent ?? '').length);
      } else {
        const kids = Array.from(node.childNodes);
        const limit = Math.min(targetOffset, kids.length);
        for (let i = 0; i < limit; i += 1) {
          if (node === root && i > 0) total += 1;
          total += (kids[i].textContent ?? '').length;
        }
      }
      found = true;
      return;
    }

    if (node.nodeType === 3) {
      total += (node.textContent ?? '').length;
      return;
    }

    const kids = Array.from(node.childNodes);
    for (let i = 0; i < kids.length; i += 1) {
      walk(kids[i], node === root, i);
      if (found) return;
    }
  };

  if (targetNode === root) {
    const kids = Array.from(root.childNodes);
    const limit = Math.min(targetOffset, kids.length);
    for (let i = 0; i < limit; i += 1) {
      if (i > 0) total += 1;
      total += (kids[i].textContent ?? '').length;
    }
    return total;
  }

  const topKids = Array.from(root.childNodes);
  for (let i = 0; i < topKids.length; i += 1) {
    walk(topKids[i], true, i);
    if (found) break;
  }
  return total;
}

function getDomSelectionOffsets(root: HTMLElement): { start: number; end: number } | null {
  const sel = window.getSelection?.();
  if (!sel || sel.rangeCount === 0) return null;
  const range = sel.getRangeAt(0);
  if (!root.contains(range.startContainer) || !root.contains(range.endContainer)) {
    return null;
  }
  const a = offsetFromNode(root, range.startContainer, range.startOffset);
  const b = offsetFromNode(root, range.endContainer, range.endOffset);
  return { start: Math.min(a, b), end: Math.max(a, b) };
}

function resolveDomPoint(root: HTMLElement, offset: number): { node: Node; offset: number } {
  let remaining = Math.max(0, offset);
  const topKids = Array.from(root.childNodes);
  if (topKids.length === 0) return { node: root, offset: 0 };

  for (let i = 0; i < topKids.length; i += 1) {
    const block = topKids[i];
    const blockLen = (block.textContent ?? '').length;
    if (remaining <= blockLen || i === topKids.length - 1) {
      const clamped = Math.min(remaining, blockLen);
      // Walk text nodes inside this block
      const walker = document.createTreeWalker(block, NodeFilter.SHOW_TEXT);
      let cur = walker.nextNode();
      let left = clamped;
      let lastText: Node | null = null;
      while (cur) {
        const len = (cur.textContent ?? '').length;
        if (left <= len) {
          return { node: cur, offset: left };
        }
        left -= len;
        lastText = cur;
        cur = walker.nextNode();
      }
      if (lastText) {
        return { node: lastText, offset: (lastText.textContent ?? '').length };
      }
      return { node: block, offset: 0 };
    }
    remaining -= blockLen + 1; // +1 for newline
  }
  return { node: root, offset: topKids.length };
}

function setDomSelectionOffsets(root: HTMLElement, start: number, end: number): void {
  const sel = window.getSelection?.();
  if (!sel) return;
  const pStart = resolveDomPoint(root, start);
  const pEnd = resolveDomPoint(root, end);
  const range = document.createRange();
  try {
    range.setStart(pStart.node, pStart.offset);
    range.setEnd(pEnd.node, pEnd.offset);
    sel.removeAllRanges();
    sel.addRange(range);
  } catch {
    // Best-effort restore if DOM was transiently detached
  }
}

export const WebRichInput = forwardRef<WebRichInputHandle, WebRichInputProps>(
  function WebRichInput(
    {
      doc,
      selection,
      placeholder,
      accessibilityLabel,
      onPlainTextChange,
      onSelectionChange,
      onShortcutFormat,
      onKeyPress,
      onFocus,
      onBlur,
    },
    ref,
  ) {
    const { colors } = useAppTheme();
    const editorRef = useRef<HTMLDivElement | null>(null);
    const lastHtmlRef = useRef<string>('');
    const isComposingRef = useRef(false);
    const latestRef = useRef({ doc, selection, onKeyPress, onPlainTextChange });
    useLayoutEffect(() => {
      latestRef.current = { doc, selection, onKeyPress, onPlainTextChange };
    });

    useImperativeHandle(
      ref,
      () => ({
        focus: () => {
          editorRef.current?.focus();
        },
        setSelection: (start: number, end: number) => {
          if (editorRef.current) {
            setDomSelectionOffsets(editorRef.current, start, end);
          }
        },
      }),
      [],
    );

    const html = buildEditorHtml(doc, {
      text: colors.text,
      textSecondary: colors.textSecondary,
      accent: colors.accent,
      accentSoft: colors.accentSoft,
      accentBorder: colors.accentBorder,
    });

    useLayoutEffect(() => {
      const el = editorRef.current;
      if (!el || isComposingRef.current) return;
      if (el.innerHTML !== html || lastHtmlRef.current !== html) {
        const wasFocused = document.activeElement === el;
        el.innerHTML = html;
        lastHtmlRef.current = html;
        if (wasFocused) {
          setDomSelectionOffsets(el, selection.start, selection.end);
        }
      }
    }, [html, selection.end, selection.start]);

    const handleInput = useCallback(() => {
      const el = editorRef.current;
      if (!el || isComposingRef.current) return;
      const nextText = readPlainTextFromDom(el);
      const sel = getDomSelectionOffsets(el) ?? {
        start: nextText.length,
        end: nextText.length,
      };
      onPlainTextChange(nextText, sel);
    }, [onPlainTextChange]);

    const handleSelectUpdate = useCallback(() => {
      const el = editorRef.current;
      if (!el) return;
      const sel = getDomSelectionOffsets(el);
      if (sel) {
        onSelectionChange(sel);
      }
    }, [onSelectionChange]);

    /** Offers a key to the composer. An Enter it does not consume becomes a plain newline. */
    const pressKey = useCallback((key: string, shiftKey: boolean, preventDefault: () => void) => {
      const el = editorRef.current;
      if (!el) return;
      const latest = latestRef.current;
      let prevented = false;
      latest.onKeyPress({
        nativeEvent: { key, shiftKey },
        preventDefault: () => {
          prevented = true;
          preventDefault();
        },
      });
      // Shift+Enter, or Return on touch, inserts a clean plain newline inside our RichDoc model.
      if (prevented || key !== 'Enter') return;
      preventDefault();
      const { text } = latest.doc;
      const sel = getDomSelectionOffsets(el) ?? latest.selection;
      const pos = sel.start + 1;
      latest.onPlainTextChange(`${text.slice(0, sel.start)}\n${text.slice(sel.end)}`, {
        start: pos,
        end: pos,
      });
    }, []);

    const handleKeyDown = useCallback(
      (e: React.KeyboardEvent<HTMLDivElement>) => {
        if ((e.metaKey || e.ctrlKey) && !e.altKey) {
          const lower = e.key.toLowerCase();
          if (lower === 'b') {
            e.preventDefault();
            onShortcutFormat('bold');
            return;
          }
          if (lower === 'i') {
            e.preventDefault();
            onShortcutFormat('italic');
            return;
          }
          if (lower === 'e') {
            e.preventDefault();
            onShortcutFormat('code');
            return;
          }
        }

        if (e.key === 'Enter') {
          // 229 marks a key the IME used itself, here to confirm the word.
          if (e.keyCode === 229) return;
          if (isComposingRef.current) {
            e.preventDefault();
            // Touch keyboards keep the current word composing while you type, so their Return is a
            // real one: take the word in, then act once the composer has rendered with it.
            if (isTouchWeb()) {
              const { shiftKey } = e;
              isComposingRef.current = false;
              handleInput();
              setTimeout(() => pressKey('Enter', shiftKey, () => {}), 0);
            }
            return;
          }
        }
        pressKey(e.key, e.shiftKey, () => e.preventDefault());
      },
      [handleInput, onShortcutFormat, pressKey],
    );

    const handlePaste = useCallback(
      (e: React.ClipboardEvent<HTMLDivElement>) => {
        const items = e.clipboardData?.items;
        if (items) {
          for (let i = 0; i < items.length; i += 1) {
            if (items[i]?.type.startsWith('image/')) {
              return; // Let MentionComposer's window image paste handler upload it
            }
          }
        }
        e.preventDefault();
        const plain = e.clipboardData?.getData('text/plain') ?? '';
        if (!plain) return;
        const el = editorRef.current;
        const sel = (el && getDomSelectionOffsets(el)) || selection;
        const normalized = plain.replace(/\r\n?/g, '\n');
        const next = `${doc.text.slice(0, sel.start)}${normalized}${doc.text.slice(sel.end)}`;
        const pos = sel.start + normalized.length;
        onPlainTextChange(next, { start: pos, end: pos });
      },
      [doc.text, onPlainTextChange, selection],
    );

    const isEmpty = doc.text.length === 0;

    return React.createElement(
      'div',
      {
        style: {
          position: 'relative',
          minHeight: 32,
          maxHeight: 120,
          overflowY: 'auto',
          padding: '4px 2px',
          fontSize: 15,
          lineHeight: '21px',
          color: colors.text,
          fontFamily: '-apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif',
        },
      },
      isEmpty
        ? React.createElement(
            'div',
            {
              style: {
                position: 'absolute',
                top: 4,
                left: 2,
                right: 2,
                color: colors.textMuted,
                pointerEvents: 'none',
                whiteSpace: 'nowrap',
                overflow: 'hidden',
                textOverflow: 'ellipsis',
                userSelect: 'none',
              },
            },
            placeholder,
          )
        : null,
      React.createElement('div', {
        ref: editorRef,
        contentEditable: true,
        suppressContentEditableWarning: true,
        role: 'textbox',
        'aria-multiline': true,
        'aria-label': accessibilityLabel ?? placeholder,
        onInput: handleInput,
        onKeyDown: handleKeyDown,
        onKeyUp: handleSelectUpdate,
        onMouseUp: handleSelectUpdate,
        onPaste: handlePaste,
        onFocus,
        onBlur,
        onCompositionStart: () => {
          isComposingRef.current = true;
        },
        onCompositionEnd: () => {
          isComposingRef.current = false;
          handleInput();
        },
        style: {
          outline: 'none',
          minHeight: 24,
          wordBreak: 'break-word',
          whiteSpace: 'pre-wrap',
          caretColor: colors.accent,
        },
      }),
    );
  },
);
