/**
 * Pure helpers for `ItemDetailScreen`: telling a missing item apart from a failed load, and
 * keeping an unsent task note with the item it was written on.
 */

export type ItemLoadFailure =
  | { kind: 'not_found' }
  | { kind: 'error'; message: string };

const MAX_ERROR_LENGTH = 240;

/** Reads the HTTP status off an `ApiError` without importing the (React Native bound) API client. */
function httpStatusOf(err: unknown): number | null {
  if (!err || typeof err !== 'object') return null;
  const status = (err as { status?: unknown }).status;
  return typeof status === 'number' ? status : null;
}

/** One plain line for a failed request. Proxy error pages and fetch internals are not shown. */
export function describeLoadError(err: unknown): string {
  const status = httpStatusOf(err);
  if (status === null) return 'Could not reach the hub. Check your connection and try again.';
  const message = err instanceof Error ? err.message.trim() : '';
  if (!message || message.startsWith('<') || message.length > MAX_ERROR_LENGTH) {
    return `Request failed (${status})`;
  }
  return message.includes(String(status)) ? message : `${message} (${status})`;
}

/** Only a 404 for the item itself means it does not exist. Everything else can be retried. */
export function classifyItemLoadError(err: unknown): ItemLoadFailure {
  if (httpStatusOf(err) === 404) return { kind: 'not_found' };
  return { kind: 'error', message: describeLoadError(err) };
}

export interface ItemNoteDrafts {
  get: (key: string) => string;
  set: (key: string, next: string | ((prev: string) => string)) => void;
  subscribe: (listener: () => void) => () => void;
}

export function createItemNoteDrafts(): ItemNoteDrafts {
  const drafts = new Map<string, string>();
  const listeners = new Set<() => void>();
  const get = (key: string) => drafts.get(key) ?? '';
  return {
    get,
    set: (key, next) => {
      const prev = get(key);
      const value = typeof next === 'function' ? next(prev) : next;
      if (value === prev) return;
      if (value) drafts.set(key, value);
      else drafts.delete(key);
      for (const listener of [...listeners]) listener();
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

/** The viewer is part of the key so a draft never shows after someone else signs in. */
export function itemNoteDraftKey(viewerId: string | null | undefined, itemId: string): string {
  return `${(viewerId ?? '').toLowerCase()}|${itemId}`;
}

/** Unsent task notes for this app session. They outlive the item screen, not a reload. */
export const itemNoteDrafts = createItemNoteDrafts();
