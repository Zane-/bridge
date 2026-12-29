import assert from 'node:assert/strict';
import test from 'node:test';

import {
  composerDraftKey,
  createDraftStore,
  type DraftStorage,
  type PendingAttachment,
} from '../app/src/lib/prefs-storage-drafts.ts';

type Listener = Parameters<DraftStorage['onExternalChange']>[0];

function memoryStorage(): DraftStorage & { entries: Map<string, string>; fromOtherTab: Listener } {
  const entries = new Map<string, string>();
  const listeners: Listener[] = [];
  return {
    entries,
    keys: () => [...entries.keys()],
    onExternalChange: (listener) => {
      listeners.push(listener);
    },
    fromOtherTab: (key, value) => {
      for (const listener of listeners) listener(key, value);
    },
    read: (key) => entries.get(key) ?? null,
    write: (key, value) => {
      if (value === null) entries.delete(key);
      else entries.set(key, value);
    },
  };
}

function attachment(id: string, uploading = false): PendingAttachment {
  return {
    localId: `local-${id}`,
    filename: `${id}.png`,
    previewUri: 'data:image/png;base64,AAAA',
    isImage: true,
    uploading,
    meta: uploading
      ? undefined
      : {
          id,
          project_slug: 'demo',
          uploader_id: 'me',
          filename: `${id}.png`,
          content_type: 'image/png',
          size_bytes: 4,
          is_image: true,
          url: `/api/attachments/${id}`,
          created_at: '2026-01-01T00:00:00Z',
        },
  };
}

const reply = { seq: 7, authorId: 'a', displayName: 'A', excerpt: 'hello' };

test('each channel keeps its own text, reply, mode and attachments', () => {
  const store = createDraftStore(null);
  store.update('a', () => ({
    text: 'for a',
    reply,
    mode: 'plan',
    attachments: [attachment('one')],
  }));
  assert.deepEqual(store.get('b'), {
    text: '',
    reply: null,
    mode: 'auto',
    attachments: [],
    sending: false,
  });
  store.update('b', () => ({ text: 'for b' }));
  assert.equal(store.get('a').text, 'for a');
  assert.equal(store.get('a').mode, 'plan');
  assert.deepEqual(store.get('a').reply, reply);
  assert.equal(store.get('a').attachments.length, 1);
});

test('a reload restores the draft, without previews, unfinished uploads or the sending flag', () => {
  const storage = memoryStorage();
  createDraftStore(storage).update('a', () => ({
    text: 'hi',
    reply,
    mode: 'build',
    attachments: [attachment('done'), attachment('half', true)],
    sending: true,
  }));
  assert.ok(![...storage.entries.values()].join().includes('base64'));

  const restored = createDraftStore(storage).get('a');
  assert.equal(restored.text, 'hi');
  assert.deepEqual(restored.reply, reply);
  assert.equal(restored.mode, 'build');
  assert.equal(restored.sending, false);
  assert.deepEqual(
    restored.attachments.map((a) => [a.meta?.id, a.uploading, a.previewUri]),
    [['done', false, undefined]],
  );
});

test('clearing a draft removes its saved entry', () => {
  const storage = memoryStorage();
  const store = createDraftStore(storage);
  store.update('a', () => ({ text: 'hi' }));
  assert.equal(storage.entries.size, 1);
  store.update('a', () => ({ text: '' }));
  assert.equal(storage.entries.size, 0);
});

test('damaged saved entries give an empty or partial draft instead of throwing', () => {
  for (const raw of ['{', 'null', '[]', '3', '{"text":5,"reply":{},"mode":"x","attachments":[1]}']) {
    const draft = createDraftStore({ ...memoryStorage(), read: () => raw }).get('a');
    assert.deepEqual(
      [draft.text, draft.reply, draft.mode, draft.attachments.length],
      ['', null, 'auto', 0],
    );
  }
});

test('subscribers hear updates until they unsubscribe, and snapshots are stable', () => {
  const store = createDraftStore(null);
  let calls = 0;
  const stop = store.subscribe(() => {
    calls += 1;
  });
  assert.equal(store.get('a'), store.get('a'));
  store.update('a', () => ({ text: 'x' }));
  stop();
  store.update('a', () => ({ text: 'y' }));
  assert.equal(calls, 1);
});

test('keys separate accounts, servers and projects, but a thread is the same in any project', () => {
  const base = { serverUrl: 'http://hub/', account: 'Me', project: 'p', channel: 'general' };
  const key = composerDraftKey(base);
  assert.equal(key, composerDraftKey({ ...base, serverUrl: 'http://hub', account: 'me' }));
  assert.notEqual(key, composerDraftKey({ ...base, project: 'q' }));
  assert.notEqual(key, composerDraftKey({ ...base, account: 'you' }));
  assert.notEqual(key, composerDraftKey({ ...base, serverUrl: 'http://other' }));
  assert.equal(
    composerDraftKey({ ...base, channel: 'thread:1' }),
    composerDraftKey({ ...base, channel: 'thread:1', project: 'q' }),
  );
});

test('signing out clears that account only, in memory and in storage', () => {
  const storage = memoryStorage();
  const mine = { serverUrl: 'http://hub', account: 'me', project: 'p', channel: 'general' };
  const myKey = composerDraftKey(mine);
  const theirKey = composerDraftKey({ ...mine, account: 'me2' });
  // Saved by an earlier page load, so never read into this store's memory.
  createDraftStore(storage).update(composerDraftKey({ ...mine, channel: 'item:1' }), () => ({
    text: 'old',
  }));
  const store = createDraftStore(storage);
  store.update(myKey, () => ({ text: 'mine' }));
  store.update(theirKey, () => ({ text: 'theirs' }));
  store.clearAccount({ serverUrl: 'http://hub/', account: 'Me' });
  assert.equal(store.get(myKey).text, '');
  assert.equal(store.get(theirKey).text, 'theirs');
  assert.equal(storage.entries.size, 1);
  // A send that fails after sign-out must not bring the draft back.
  store.update(myKey, () => ({ sending: false }));
  assert.equal(storage.entries.size, 1);
});

test('a draft sent in another tab is dropped here, but an upload in this tab goes on', () => {
  const storage = memoryStorage();
  const store = createDraftStore(storage);
  store.update('a', () => ({ text: 'hi', attachments: [attachment('half', true)] }));
  const [saved] = storage.entries.keys();
  storage.fromOtherTab(saved, null);
  assert.equal(store.get('a').text, '');
  assert.equal(store.get('a').attachments.length, 1);
  storage.fromOtherTab('unrelated', 'x');
});
