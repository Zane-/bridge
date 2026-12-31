// The LiveKit room session shared by web and iPhone. Each platform supplies only how it
// claims the device's audio and plays remote tracks.
// Relative `.ts` imports so `node --test` can load this file.
import {
  DisconnectReason,
  type Participant,
  type RemoteParticipant,
  type RemoteTrack,
  type RemoteTrackPublication,
  Room,
  RoomEvent,
  type RoomOptions,
  Track,
} from 'livekit-client';

import type { CallTicket } from '../types/bridge.ts';
import {
  INITIAL_VOICE_MEDIA_STATE,
  type VoiceAudioCaptureOptions,
  type VoiceMediaAdapter,
  type VoiceMediaListener,
  type VoiceMediaSessionState,
} from './voice-media-types.ts';
import {
  DEFAULT_AUDIO_CAPTURE_OPTIONS,
  describeVoiceDisconnect,
  normalizeConnectError,
  normalizeMicrophoneError,
  parseLiveKitIdentity,
  type VoiceDisconnectKind,
  type VoiceIdentity,
} from './voice.ts';

export interface VoiceAudioPlatform {
  /** Throws when this environment cannot run call audio at all. */
  assertSupported: () => void;
  /** Claims the device's audio session. Every success is matched by one `release`. */
  acquire: () => Promise<void>;
  release: () => Promise<void>;
  /** Takes a held session back after the system interrupted it. */
  reclaim: () => Promise<void>;
  /** Plays a remote audio track and returns how to stop, or null if nothing to manage. */
  attach: (track: RemoteTrack) => (() => void) | null;
  /** Unblocks playback where the platform can refuse it until a tap. */
  startPlayback: (room: Room) => Promise<void>;
}

function resolveCaptureOptions(
  options?: Partial<VoiceAudioCaptureOptions>,
): VoiceAudioCaptureOptions {
  return {
    echoCancellation:
      options?.echoCancellation ?? DEFAULT_AUDIO_CAPTURE_OPTIONS.echoCancellation,
    noiseSuppression:
      options?.noiseSuppression ?? DEFAULT_AUDIO_CAPTURE_OPTIONS.noiseSuppression,
  };
}

function mapDisconnectReason(reason?: DisconnectReason): VoiceDisconnectKind {
  switch (reason) {
    case DisconnectReason.CLIENT_INITIATED:
      return 'client_initiated';
    case DisconnectReason.DUPLICATE_IDENTITY:
      return 'duplicate_identity';
    case DisconnectReason.PARTICIPANT_REMOVED:
      return 'participant_removed';
    case DisconnectReason.ROOM_DELETED:
      return 'room_deleted';
    case DisconnectReason.ROOM_CLOSED:
      return 'room_closed';
    case DisconnectReason.SERVER_SHUTDOWN:
      return 'server_shutdown';
    case DisconnectReason.JOIN_FAILURE:
      return 'join_failure';
    default:
      return 'other';
  }
}

interface AttachedAudioEntry {
  participantIdentity: string;
  stop: () => void;
}

export class LiveKitVoiceAdapter implements VoiceMediaAdapter {
  readonly available = true;
  readonly unavailableReason = null;
  readonly defaultCaptureOptions: VoiceAudioCaptureOptions = {
    ...DEFAULT_AUDIO_CAPTURE_OPTIONS,
  };

  private readonly platform: VoiceAudioPlatform;
  private readonly createRoom: (options: RoomOptions) => Room;
  private state: VoiceMediaSessionState = { ...INITIAL_VOICE_MEDIA_STATE };
  private readonly listeners = new Set<VoiceMediaListener>();
  private room: Room | null = null;
  private connectSeq = 0;
  private desiredMicEnabled = false;
  private captureOptions: VoiceAudioCaptureOptions = {
    ...DEFAULT_AUDIO_CAPTURE_OPTIONS,
  };
  private micOpChain: Promise<boolean> = Promise.resolve(false);
  private readonly attachedAudio = new Map<string, AttachedAudioEntry>();
  private sessionChain: Promise<void> = Promise.resolve();
  private holdsSession = false;

  constructor(
    platform: VoiceAudioPlatform,
    createRoom: (options: RoomOptions) => Room = (options) => new Room(options),
  ) {
    this.platform = platform;
    this.createRoom = createRoom;
  }

  getState = (): VoiceMediaSessionState => this.state;

  subscribe = (listener: VoiceMediaListener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  /** Call when the app returns to the foreground; does nothing outside a call. */
  reclaimAudioSession = (): Promise<void> =>
    this.queueSession(async () => {
      if (this.holdsSession) await this.platform.reclaim();
    }).catch(() => {});

  // Session calls run one at a time, in the order they were asked for.
  private queueSession(step: () => Promise<void>): Promise<void> {
    const op = this.sessionChain.then(step);
    this.sessionChain = op.catch(() => {});
    return op;
  }

  private acquireSession(): Promise<void> {
    return this.queueSession(async () => {
      if (this.holdsSession) return;
      await this.platform.acquire();
      this.holdsSession = true;
    });
  }

  private releaseSession(): Promise<void> {
    return this.queueSession(async () => {
      if (!this.holdsSession) return;
      this.holdsSession = false;
      await this.platform.release();
    }).catch(() => {});
  }

  private updateState(patch: Partial<VoiceMediaSessionState>): void {
    const next: VoiceMediaSessionState = { ...this.state, ...patch };
    this.state = next;
    for (const listener of this.listeners) {
      listener(next);
    }
  }

  private audioTrackKey(track: RemoteTrack, participantIdentity: string): string {
    return track.sid || `${participantIdentity}:${track.mediaStreamTrack?.id || 'audio'}`;
  }

  private attachRemoteAudioTrack(track: RemoteTrack, participantIdentity: string): void {
    if (track.kind !== Track.Kind.Audio) return;
    const key = this.audioTrackKey(track, participantIdentity);
    if (this.attachedAudio.has(key)) return;
    const stop = this.platform.attach(track);
    if (stop) this.attachedAudio.set(key, { participantIdentity, stop });
  }

  private detachRemoteAudioTrack(track: RemoteTrack, participantIdentity: string): void {
    const key = this.audioTrackKey(track, participantIdentity);
    const entry = this.attachedAudio.get(key);
    if (!entry) return;
    entry.stop();
    this.attachedAudio.delete(key);
  }

  private detachParticipantAudio(participantIdentity: string): void {
    for (const [key, entry] of this.attachedAudio.entries()) {
      if (entry.participantIdentity !== participantIdentity) continue;
      entry.stop();
      this.attachedAudio.delete(key);
    }
  }

  private detachAllAudio(): void {
    for (const entry of this.attachedAudio.values()) {
      entry.stop();
    }
    this.attachedAudio.clear();
  }

  private attachExistingRemoteAudio(room: Room): void {
    for (const participant of room.remoteParticipants.values()) {
      for (const pub of participant.trackPublications.values()) {
        if (pub.isSubscribed && pub.track && pub.track.kind === Track.Kind.Audio) {
          this.attachRemoteAudioTrack(pub.track as RemoteTrack, participant.identity);
        }
      }
    }
  }

  private syncLocalMicState(room: Room): void {
    if (this.room !== room) return;
    this.updateState({
      muted: !room.localParticipant.isMicrophoneEnabled,
    });
  }

  private bindRoomEvents(room: Room): void {
    room.on(RoomEvent.Connected, () => {
      if (this.room !== room) return;
      this.updateState({
        connected: true,
        connecting: false,
        reconnecting: false,
        canPlaybackAudio: room.canPlaybackAudio,
        muted: !room.localParticipant.isMicrophoneEnabled,
        lastDisconnectKind: null,
      });
    });

    room.on(RoomEvent.Reconnecting, () => {
      if (this.room !== room) return;
      this.updateState({ reconnecting: true });
    });

    room.on(RoomEvent.Reconnected, () => {
      if (this.room !== room) return;
      this.attachExistingRemoteAudio(room);
      this.updateState({
        connected: true,
        reconnecting: false,
        canPlaybackAudio: room.canPlaybackAudio,
        muted: !room.localParticipant.isMicrophoneEnabled,
      });
    });

    room.on(RoomEvent.Disconnected, (reason?: DisconnectReason) => {
      if (this.room !== room) return;
      this.room = null;
      this.desiredMicEnabled = false;
      this.detachAllAudio();
      void this.releaseSession();
      const kind = mapDisconnectReason(reason);
      this.updateState({
        connected: false,
        connecting: false,
        reconnecting: false,
        muted: true,
        speaking: false,
        canPlaybackAudio: true,
        activeSpeakers: [],
        error: describeVoiceDisconnect(kind),
        lastDisconnectKind: kind,
      });
    });

    room.on(
      RoomEvent.TrackSubscribed,
      (
        track: RemoteTrack,
        _pub: RemoteTrackPublication,
        participant: RemoteParticipant,
      ) => {
        if (this.room !== room) return;
        this.attachRemoteAudioTrack(track, participant.identity);
      },
    );

    room.on(
      RoomEvent.TrackUnsubscribed,
      (
        track: RemoteTrack,
        _pub: RemoteTrackPublication,
        participant: RemoteParticipant,
      ) => {
        if (this.room !== room) return;
        if (track.kind === Track.Kind.Audio) {
          this.detachRemoteAudioTrack(track, participant.identity);
        }
      },
    );

    room.on(RoomEvent.ParticipantDisconnected, (participant: RemoteParticipant) => {
      if (this.room !== room) return;
      this.detachParticipantAudio(participant.identity);
    });

    room.on(RoomEvent.ActiveSpeakersChanged, (speakers: Participant[]) => {
      if (this.room !== room) return;
      const mapped: VoiceIdentity[] = [];
      let localSpeaking = false;
      for (const participant of speakers) {
        if (participant.isLocal) localSpeaking = true;
        const parsed = parseLiveKitIdentity(participant.identity);
        if (parsed) mapped.push(parsed);
      }
      this.updateState({
        speaking: localSpeaking,
        activeSpeakers: mapped,
      });
    });

    room.on(RoomEvent.AudioPlaybackStatusChanged, () => {
      if (this.room !== room) return;
      this.updateState({ canPlaybackAudio: room.canPlaybackAudio });
    });

    room.on(RoomEvent.LocalTrackPublished, () => this.syncLocalMicState(room));
    room.on(RoomEvent.LocalTrackUnpublished, () => this.syncLocalMicState(room));
    room.on(RoomEvent.TrackMuted, (_pub, participant) => {
      if (this.room !== room || !participant.isLocal) return;
      this.syncLocalMicState(room);
    });
    room.on(RoomEvent.TrackUnmuted, (_pub, participant) => {
      if (this.room !== room || !participant.isLocal) return;
      this.syncLocalMicState(room);
    });

    room.on(RoomEvent.MediaDevicesError, (err: Error) => {
      if (this.room !== room) return;
      this.updateState({
        error: normalizeMicrophoneError(err),
        muted: !room.localParticipant.isMicrophoneEnabled,
      });
    });
  }

  private async tearDownRoom(target: Room | null): Promise<void> {
    if (this.room === target) {
      this.room = null;
    }
    // A newer call's room owns the attached audio; leave it alone.
    if (this.room === null) this.detachAllAudio();
    if (!target) return;
    try {
      await target.disconnect(true);
    } catch {
      // Best-effort cleanup when closing or replacing a LiveKit session.
    }
  }

  private failConnect(err: unknown): Error {
    const message = normalizeConnectError(err);
    this.updateState({
      connected: false,
      connecting: false,
      reconnecting: false,
      muted: true,
      speaking: false,
      activeSpeakers: [],
      error: message,
    });
    return new Error(message);
  }

  connect = async (
    ticket: CallTicket,
    options?: Partial<VoiceAudioCaptureOptions>,
  ): Promise<void> => {
    this.platform.assertSupported();

    const seq = ++this.connectSeq;
    const captureOpts = resolveCaptureOptions(options);
    this.captureOptions = captureOpts;
    this.desiredMicEnabled = false;

    const previous = this.room;
    this.room = null;
    this.updateState({
      connected: false,
      connecting: true,
      reconnecting: false,
      muted: true,
      speaking: false,
      activeSpeakers: [],
      error: null,
      lastDisconnectKind: null,
    });
    await this.tearDownRoom(previous);
    if (seq !== this.connectSeq) return;

    try {
      // Refused while a phone call owns the microphone.
      await this.acquireSession();
    } catch (err) {
      if (seq !== this.connectSeq) return;
      throw this.failConnect(err);
    }
    // Whoever superseded this attempt queued its own release behind the acquire.
    if (seq !== this.connectSeq) return;

    let room: Room | null = null;
    try {
      room = this.createRoom({
        audioCaptureDefaults: captureOpts,
        publishDefaults: {
          stopMicTrackOnMute: false,
        },
        adaptiveStream: false,
        dynacast: false,
        disconnectOnPageLeave: true,
      });
      this.room = room;
      this.bindRoomEvents(room);
      // Pass ticket.token strictly into LiveKit connect; never retain or log it.
      await room.connect(ticket.url, ticket.token, { autoSubscribe: true });
    } catch (err) {
      if (this.room === room) {
        this.room = null;
      }
      if (this.room === null) this.detachAllAudio();
      try {
        await room?.disconnect(true);
      } catch {
        // Ignore teardown error after failed connect.
      }
      if (seq !== this.connectSeq) return;
      await this.releaseSession();
      if (seq !== this.connectSeq) return;
      throw this.failConnect(err);
    }

    if (seq !== this.connectSeq || this.room !== room) {
      await this.tearDownRoom(room);
      return;
    }

    this.attachExistingRemoteAudio(room);
    await this.platform.startPlayback(room).catch(() => {});
    if (seq !== this.connectSeq || this.room !== room) {
      await this.tearDownRoom(room);
      return;
    }

    this.updateState({
      connected: true,
      connecting: false,
      reconnecting: false,
      muted: !room.localParticipant.isMicrophoneEnabled,
      canPlaybackAudio: room.canPlaybackAudio,
      error: null,
      lastDisconnectKind: null,
    });
  };

  disconnect = async (): Promise<void> => {
    const seq = ++this.connectSeq;
    this.desiredMicEnabled = false;
    const active = this.room;
    this.room = null;
    this.updateState({ ...INITIAL_VOICE_MEDIA_STATE });
    await this.tearDownRoom(active);
    // A newer connect keeps the session.
    if (seq === this.connectSeq) await this.releaseSession();
  };

  setMicrophoneEnabled = (
    enabled: boolean,
    options?: Partial<VoiceAudioCaptureOptions>,
  ): Promise<boolean> => {
    this.desiredMicEnabled = enabled;
    if (options) {
      this.captureOptions = resolveCaptureOptions(options);
    }

    const op = this.micOpChain.then(async (): Promise<boolean> => {
      const room = this.room;
      if (!room || !this.state.connected) {
        return false;
      }
      const target = this.desiredMicEnabled;
      const isCurrent = room.localParticipant.isMicrophoneEnabled;
      if (isCurrent === target) {
        this.updateState({ muted: !isCurrent, error: target ? null : this.state.error });
        return isCurrent;
      }

      try {
        await room.localParticipant.setMicrophoneEnabled(
          target,
          target ? this.captureOptions : undefined,
        );
        if (this.room !== room) return false;
        const actual = room.localParticipant.isMicrophoneEnabled;
        this.updateState({
          muted: !actual,
          ...(target && actual ? { error: null } : {}),
        });
        return actual;
      } catch (err) {
        if (this.room !== room) return false;
        // If a newer toggle (e.g. PTT release) already overrode this request, let it settle.
        if (this.desiredMicEnabled !== target) {
          return room.localParticipant.isMicrophoneEnabled;
        }
        const message = normalizeMicrophoneError(err);
        this.updateState({
          muted: !room.localParticipant.isMicrophoneEnabled,
          error: message,
        });
        throw new Error(message);
      }
    });

    this.micOpChain = op.catch(() => false);
    return op;
  };

  resumeAudio = async (): Promise<boolean> => {
    const room = this.room;
    if (!room) return false;
    try {
      await this.platform.startPlayback(room);
    } catch {
      // Browser may still require a direct click/tap gesture.
    }
    const allowed = room.canPlaybackAudio;
    this.updateState({ canPlaybackAudio: allowed });
    return allowed;
  };

  clearError = (): void => {
    if (this.state.error !== null) {
      this.updateState({ error: null });
    }
  };
}
