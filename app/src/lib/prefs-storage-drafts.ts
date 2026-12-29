/**
 * Per-channel composer drafts: text, reply target, turn mode and attachments.
 *
 * Drafts live outside React so switching channel, closing a thread or finishing an upload in the
 * background can never move them to another channel. A `DraftStorage` additionally lets them
 * survive a reload. This module imports nothing at runtime, so it can be tested in Node.
 */
import type { AttachmentMeta } from '@/types/bridge';

export type ComposerTurnMode = 'auto' | 'discuss' | 'plan' | 'build';

export interface ReplyContext {
  seq: number;
  authorId: string;
  displayName: string;
  excerpt: string;
}

export interface PendingAttachment {
  localId: string;
  filename: string;
  previewUri?: string;
  isImage: boolean;
  uploading: boolean;
  meta?: AttachmentMeta;
  error?: string;
}

export interface ComposerDraft {
  readonly text: string;
  readonly reply: ReplyContext | null;
  readonly mode: ComposerTurnMode;
  readonly attachments: readonly PendingAttachment[];
  /** A send of this draft is in flight. Never saved: a reload ends the request. */
  readonly sending: boolean;
}

/** Synchronous, so a restored draft is there on the first render and typing cannot race it. */
export interface DraftStorage {
  read: (key: string) => string | null;
  /** `null` removes the entry. */
  write: (key: string, value: string | null) => void;
  keys: () => string[];
  /** Reports entries another tab wrote or removed. */
  onExternalChange: (listener: (key: string, value: string | null) => void) => void;
}

export interface DraftStore {
  get: (key: string) => ComposerDraft;
  update: (key: string, change: (draft: ComposerDraft) => Partial<ComposerDraft>) => void;
  /** Drops every draft of one account, e.g. when it signs out of a shared browser. */
  clearAccount: (scope: { serverUrl: string; account: string }) => void;
  subscribe: (listener: () => void) => () => void;
}

const STORAGE_PREFIX = 'bridge.draft.v1:';

const EMPTY_DRAFT: ComposerDraft = {
  text: '',
  reply: null,
  mode: 'auto',
  attachments: [],
  sending: false,
};

function accountKeyParts(scope: { serverUrl: string; account: string }): [string, string] {
  return [scope.serverUrl.trim().replace(/\/+$/, ''), scope.account.trim().toLowerCase()];
}

/**
 * Identifies one composer. Named channels exist in every project, so they include the project;
 * thread and item ids are already unique. The account keeps drafts apart on a shared browser.
 */
export function composerDraftKey(scope: {
  serverUrl: string;
  account: string;
  project: string;
  channel: string;
}): string {
  const perProject = !/^(thread|item):/.test(scope.channel);
  return JSON.stringify([
    ...accountKeyParts(scope),
    perProject ? scope.project : '',
    scope.channel,
  ]);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

function serializeDraft(draft: ComposerDraft): string | null {
  // Only finished uploads can be restored. The preview may be a data URI of the whole file, so it
  // is dropped and the tray falls back to the uploaded copy.
  const uploaded = draft.attachments.flatMap((a) => (a.meta && !a.uploading ? [a.meta] : []));
  if (!draft.text && !draft.reply && draft.mode === 'auto' && uploaded.length === 0) return null;
  return JSON.stringify({
    text: draft.text,
    reply: draft.reply,
    mode: draft.mode,
    attachments: uploaded,
  });
}

function parseDraft(raw: string | null): ComposerDraft {
  if (!raw) return EMPTY_DRAFT;
  let data: unknown;
  try {
    data = JSON.parse(raw);
  } catch {
    return EMPTY_DRAFT;
  }
  if (!isRecord(data)) return EMPTY_DRAFT;

  const { reply, mode } = data;
  const validReply =
    isRecord(reply) &&
    typeof reply.seq === 'number' &&
    typeof reply.authorId === 'string' &&
    typeof reply.displayName === 'string' &&
    typeof reply.excerpt === 'string';
  const metas = Array.isArray(data.attachments) ? data.attachments : [];

  return {
    text: typeof data.text === 'string' ? data.text : '',
    reply: validReply ? (reply as unknown as ReplyContext) : null,
    mode: mode === 'discuss' || mode === 'plan' || mode === 'build' ? mode : 'auto',
    attachments: metas
      .filter(
        (m) =>
          isRecord(m) &&
          typeof m.id === 'string' &&
          typeof m.url === 'string' &&
          typeof m.filename === 'string' &&
          typeof m.size_bytes === 'number',
      )
      .map((m) => {
        const meta = m as AttachmentMeta;
        return {
          localId: `att-${meta.id}`,
          filename: meta.filename,
          isImage: Boolean(meta.is_image),
          uploading: false,
          meta,
        };
      }),
    sending: false,
  };
}

export function createDraftStore(storage: DraftStorage | null): DraftStore {
  const drafts = new Map<string, ComposerDraft>();
  const listeners = new Set<() => void>();

  const get = (key: string): ComposerDraft => {
    let draft = drafts.get(key);
    if (!draft) {
      draft = parseDraft(storage?.read(STORAGE_PREFIX + key) ?? null);
      drafts.set(key, draft);
    }
    return draft;
  };

  const notify = () => {
    for (const listener of [...listeners]) listener();
  };

  // Follow the other tabs. Otherwise a tab still holding a draft that was sent or cleared
  // elsewhere would save it again on its next edit.
  storage?.onExternalChange((storageKey, value) => {
    if (!storageKey.startsWith(STORAGE_PREFIX)) return;
    const key = storageKey.slice(STORAGE_PREFIX.length);
    const prev = drafts.get(key);
    if (!prev) return; // Not read yet: the first `get` finds the new value
    const saved = parseDraft(value);
    drafts.set(key, {
      ...saved,
      attachments: [...saved.attachments, ...prev.attachments.filter((a) => a.uploading)],
      sending: prev.sending,
    });
    notify();
  });

  return {
    get,
    clearAccount: (scope) => {
      const ofAccount = `${JSON.stringify(accountKeyParts(scope)).slice(0, -1)},`;
      for (const key of [...drafts.keys()]) {
        if (key.startsWith(ofAccount)) drafts.delete(key);
      }
      for (const key of storage?.keys() ?? []) {
        if (key.startsWith(STORAGE_PREFIX + ofAccount)) storage?.write(key, null);
      }
      notify();
    },
    update: (key, change) => {
      const prev = get(key);
      const next = { ...prev, ...change(prev) };
      drafts.set(key, next);
      const saved = serializeDraft(next);
      if (saved !== serializeDraft(prev)) storage?.write(STORAGE_PREFIX + key, saved);
      notify();
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}
