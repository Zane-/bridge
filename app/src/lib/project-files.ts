import type { FileRef, ProjectFile } from '@/types/bridge';

export function isPdfFile(item: Pick<ProjectFile, 'content_type' | 'filename'>): boolean {
  const ct = item.content_type.toLowerCase();
  const name = item.filename.toLowerCase();
  return ct === 'application/pdf' || name.endsWith('.pdf');
}

/**
 * Formats a compact clickable source chip for a file reference.
 * Uses `· OP` only for `thread:` opening posts, `· description` for `item:` descriptions,
 * and omits the suffix for other non-message references (e.g. approval cards without `message_seq`).
 */
export function formatFileRefLabel(ref: Pick<FileRef, 'channel' | 'message_seq'>): string {
  const isThread = ref.channel.startsWith('thread:');
  const isItem = ref.channel.startsWith('item:');
  const ch = isThread
    ? `thread:${ref.channel.slice('thread:'.length, 'thread:'.length + 8)}`
    : isItem
      ? `item:${ref.channel.slice('item:'.length, 'item:'.length + 8)}`
      : `#${ref.channel}`;
  if (ref.message_seq != null) {
    return `${ch} · #${ref.message_seq}`;
  }
  if (isThread) {
    return `${ch} · OP`;
  }
  if (isItem) {
    return `${ch} · description`;
  }
  return ch;
}

/**
 * Sanitizes an identifier into a single safe cache path segment.
 */
export function sanitizeCacheSegment(raw: string): string {
  const cleaned = raw.replace(/[^A-Za-z0-9_-]+/g, '_').replace(/^_+|_+$/g, '');
  return cleaned.slice(0, 64) || 'file';
}

/**
 * Sanitizes an untrusted attachment filename into a safe single basename for temporary storage
 * while keeping its file extension intact for iOS Quick Look and Save to Files.
 */
export function sanitizeDownloadFilename(raw: string): string {
  const base = raw.split(/[/\\]/).pop() ?? '';
  const cleaned = base
    .replace(/[\u0000-\u001f\u007f:*?"<>|]/g, '_')
    .trim()
    .replace(/^\.+/, '');
  if (!cleaned) return 'attachment';
  if (cleaned.length <= 120) return cleaned;
  const dotIdx = cleaned.lastIndexOf('.');
  if (dotIdx > 0 && cleaned.length - dotIdx <= 16) {
    const ext = cleaned.slice(dotIdx);
    return `${cleaned.slice(0, 120 - ext.length)}${ext}`;
  }
  return cleaned.slice(0, 120);
}
