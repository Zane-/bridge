// Strict offline sandboxed HTML mockup builder for Bridge visual replies.
//
// Security invariants:
// 1. Web renders inside `<iframe sandbox="allow-scripts" srcDoc=...>` WITHOUT `allow-same-origin`,
//    so the frame has a unique opaque null origin with zero access to Bridge cookies or storage.
// 2. Every rendered HTML payload receives an egress-blocking Content-Security-Policy meta tag
//    injected before any script/link/style element can execute:
//      default-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none';
//      frame-src 'none'; object-src 'none'; media-src 'none'; worker-src 'none';
//      script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:;
// 3. `<base>` and `<meta http-equiv="refresh">` tags are stripped before injection.

export const SANDBOX_CSP =
  "default-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; object-src 'none'; media-src 'none'; worker-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:;";

export const MAX_SANDBOX_HTML_BYTES = 512 * 1024;

const PREVIEW_FENCE_LANGS = new Set([
  'html-preview',
  'mockup',
  'html-mockup',
  'visual',
  'widget',
]);

export function isHtmlPreviewFenceLang(lang?: string | null): boolean {
  if (!lang) return false;
  return PREVIEW_FENCE_LANGS.has(lang.trim().toLowerCase());
}

export function looksLikePreviewableHtml(lang?: string | null, content?: string): boolean {
  if (!lang || !content) return false;
  const lower = lang.trim().toLowerCase();
  if (lower !== 'html' && lower !== 'htm' && lower !== 'svg') return false;
  if (lower === 'svg') return /<svg[\s>]/i.test(content);
  return /<(?:!doctype|html|head|body|style|div|section|main|header|svg|canvas|table|button)\b/i.test(
    content,
  );
}

export function isHtmlAttachmentLabel(label?: string | null): boolean {
  if (!label) return false;
  const trimmed = label.trim().toLowerCase();
  return (
    trimmed.endsWith('.html') ||
    trimmed.endsWith('.htm') ||
    trimmed.startsWith('mockup:') ||
    trimmed.startsWith('preview:')
  );
}

function escapeHtmlAttr(value: string): string {
  return value.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;');
}

export function buildSandboxedHtmlDocument(
  rawHtml: string,
  themeMode: 'dark' | 'light' = 'dark',
): string {
  // Strip <base> and meta refresh tags defensively before injecting strict CSP.
  const cleaned = rawHtml
    .replace(/<base\b[^>]*>/gi, '')
    .replace(/<meta\b[^>]*http-equiv\s*=\s*["']?refresh["']?[^>]*>/gi, '');

  const cspMeta = `<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1.0"><meta http-equiv="Content-Security-Policy" content="${escapeHtmlAttr(SANDBOX_CSP)}">`;

  const headMatch = /<head\b[^>]*>/i.exec(cleaned);
  const scriptMatch = /<script\b/i.exec(cleaned);
  const bodyMatch = /<body\b/i.exec(cleaned);

  // Only inject inside an existing <head> if it appears cleanly before any <script> or <body>.
  if (
    headMatch &&
    (!scriptMatch || headMatch.index < scriptMatch.index) &&
    (!bodyMatch || headMatch.index < bodyMatch.index)
  ) {
    const insertPos = headMatch.index + headMatch[0].length;
    return `${cleaned.slice(0, insertPos)}\n${cspMeta}\n${cleaned.slice(insertPos)}`;
  }

  const htmlMatch = /<html\b[^>]*>/i.exec(cleaned);
  if (
    htmlMatch &&
    (!scriptMatch || htmlMatch.index < scriptMatch.index) &&
    (!bodyMatch || htmlMatch.index < bodyMatch.index)
  ) {
    const insertPos = htmlMatch.index + htmlMatch[0].length;
    return `${cleaned.slice(0, insertPos)}\n<head>${cspMeta}</head>\n${cleaned.slice(insertPos)}`;
  }

  const bg = themeMode === 'dark' ? '#0d1117' : '#ffffff';
  const fg = themeMode === 'dark' ? '#e6edf3' : '#1f2328';
  return `<!doctype html>
<html>
<head>
${cspMeta}
<style>
  * { box-sizing: border-box; }
  html, body {
    margin: 0;
    padding: 12px;
    background: ${bg};
    color: ${fg};
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    line-height: 1.45;
  }
</style>
</head>
<body>
${cleaned}
</body>
</html>`;
}
