import assert from 'node:assert/strict';
import test from 'node:test';

import { DisconnectReason, RoomEvent, Track } from 'livekit-client';

import { LiveKitVoiceAdapter } from '../src/lib/voice-media-room.ts';

const TICKET = { url: 'wss://example.invalid', token: 't', identity: 'human:a', expires_at: '' };

function fakeRoom({ connectError = null } = {}) {
  const handlers = new Map();
  return {
    remoteParticipants: new Map(),
    localParticipant: { isMicrophoneEnabled: false },
    canPlaybackAudio: true,
    disconnects: 0,
    on(event, handler) {
      handlers.set(event, handler);
    },
    emit(event, ...args) {
      handlers.get(event)?.(...args);
    },
    async connect() {
      if (connectError) throw connectError;
    },
    async disconnect() {
      this.disconnects += 1;
    },
  };
}

function setup({ rooms = [fakeRoom()], acquireError = null, createRoom = null } = {}) {
  const calls = [];
  const stopped = [];
  const queue = [...rooms];
  const platform = {
    assertSupported: () => {},
    acquire: async () => {
      if (acquireError) throw acquireError;
      calls.push('acquire');
    },
    release: async () => {
      calls.push('release');
    },
    reclaim: async () => {
      calls.push('reclaim');
    },
    attach: (track) => () => {
      stopped.push(track.sid);
    },
    startPlayback: async () => {},
  };
  const adapter = new LiveKitVoiceAdapter(platform, createRoom ?? (() => queue.shift()));
  return { adapter, calls, stopped };
}

const settle = () => new Promise((resolve) => setImmediate(resolve));

test('a call claims the audio session and leaving gives it back', async () => {
  const { adapter, calls } = setup();
  await adapter.connect(TICKET);
  assert.equal(adapter.getState().connected, true);
  await adapter.disconnect();
  await adapter.disconnect();
  assert.deepEqual(calls, ['acquire', 'release']);
});

test('a failed join releases the session and is not left connecting', async () => {
  const { adapter, calls } = setup({ rooms: [fakeRoom({ connectError: new Error('nope') })] });
  await assert.rejects(adapter.connect(TICKET), /nope/);
  assert.equal(adapter.getState().connecting, false);
  assert.deepEqual(calls, ['acquire', 'release']);
});

test('a refused audio session, as during a phone call, fails the join cleanly', async () => {
  const room = fakeRoom();
  const { adapter, calls } = setup({ rooms: [room], acquireError: new Error('session busy') });
  await assert.rejects(adapter.connect(TICKET), /session busy/);
  assert.equal(adapter.getState().connecting, false);
  assert.equal(adapter.getState().connected, false);
  await adapter.disconnect();
  assert.deepEqual(calls, []);
});

test('a dropped room releases the session', async () => {
  const room = fakeRoom();
  const { adapter, calls } = setup({ rooms: [room] });
  await adapter.connect(TICKET);
  room.emit(RoomEvent.Disconnected, DisconnectReason.SERVER_SHUTDOWN);
  await settle();
  assert.equal(adapter.getState().connected, false);
  assert.equal(adapter.getState().lastDisconnectKind, 'server_shutdown');
  assert.deepEqual(calls, ['acquire', 'release']);
});

test('switching calls keeps one session, even when the old leave finishes late', async () => {
  const { adapter, calls } = setup({ rooms: [fakeRoom(), fakeRoom()] });
  await adapter.connect(TICKET);
  const leaving = adapter.disconnect();
  await adapter.connect(TICKET);
  await leaving;
  await settle();
  assert.equal(adapter.getState().connected, true);
  assert.deepEqual(calls, ['acquire']);
});

test('returning to the app reclaims the session only during a call', async () => {
  const { adapter, calls } = setup();
  await adapter.reclaimAudioSession();
  await adapter.connect(TICKET);
  await adapter.reclaimAudioSession();
  await adapter.disconnect();
  await adapter.reclaimAudioSession();
  assert.deepEqual(calls, ['acquire', 'reclaim', 'release']);
});

for (const outcome of ['resolves', 'rejects']) {
  test(`an old join that ${outcome} late leaves the newer call's audio attached`, async () => {
    const old = fakeRoom();
    let finish;
    old.connect = () =>
      new Promise((resolve, reject) => {
        finish = outcome === 'resolves' ? resolve : () => reject(new Error('cancelled'));
      });
    const next = fakeRoom();
    const { adapter, calls, stopped } = setup({ rooms: [old, next] });

    const first = adapter.connect(TICKET);
    await settle();
    await adapter.connect(TICKET);
    const track = { kind: Track.Kind.Audio, sid: 'TR_next' };
    next.emit(RoomEvent.TrackSubscribed, track, {}, { identity: 'human:b' });
    finish();
    await first;

    assert.deepEqual(stopped, []);
    assert.equal(adapter.getState().connected, true);
    assert.deepEqual(calls, ['acquire']);
    await adapter.disconnect();
    assert.deepEqual(stopped, ['TR_next']);
  });
}

test('a room that cannot be created releases the session and is not left connecting', async () => {
  const { adapter, calls } = setup({
    createRoom: () => {
      throw new Error('no WebRTC');
    },
  });
  await assert.rejects(adapter.connect(TICKET), /no WebRTC/);
  assert.equal(adapter.getState().connecting, false);
  assert.deepEqual(calls, ['acquire', 'release']);
});
