/**
 * Converts Markdown chat text into clean, readable plain text suitable for native
 * character-level text selection (strips formatting markers while keeping code,
 * mentions, links, SHAs, and list structure intact).
 */
export function markdownToSelectablePlainText(raw: string): string {
  const lines = raw.replace(/\r\n/g, '\n').split('\n');
  const out: string[] = [];
  let inFence = false;

  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith('```')) {
      inFence = !inFence;
      continue;
    }
    if (inFence) {
      out.push(line);
      continue;
    }

    let cleaned = line;
    // Headings: "## Title" -> "Title"
    cleaned = cleaned.replace(/^\s{0,3}#{1,6}\s+/, '');
    // Blockquotes: "> quote" -> "quote"
    cleaned = cleaned.replace(/^\s*>\s?/, '');
    // Markdown links & images: ![alt](url) -> alt, [label](url) -> label (url)
    cleaned = cleaned.replace(/!\[([^\]]*)\]\([^)]+\)/g, '$1');
    cleaned = cleaned.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_m, label: string, url: string) => {
      const cleanLabel = label.trim();
      const cleanUrl = url.trim();
      if (!cleanLabel) return cleanUrl;
      if (cleanUrl.startsWith('bridge://') || cleanUrl.startsWith('/')) return cleanLabel;
      return cleanLabel === cleanUrl ? cleanLabel : `${cleanLabel} (${cleanUrl})`;
    });
    // Inline code backticks
    cleaned = cleaned.replace(/`([^`\n]+)`/g, '$1');
    // Bold + italic markers (***x***, **x**, ~~x~~, *x*)
    cleaned = cleaned.replace(/\*\*\*([^*\n]+)\*\*\*/g, '$1');
    cleaned = cleaned.replace(/\*\*([^*\n]+)\*\*/g, '$1');
    cleaned = cleaned.replace(/~~([^~\n]+)~~/g, '$1');
    cleaned = cleaned.replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s).,!?:;]|$)/g, '$1$2');

    out.push(cleaned);
  }

  return out.join('\n').trim();
}
