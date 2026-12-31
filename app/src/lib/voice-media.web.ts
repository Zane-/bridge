import {
  DisconnectReason,
  type Participant,
  type RemoteParticipant,
  type RemoteTrack,
  type RemoteTrackPublication,
  Room,
  RoomEvent,
  Track,
} from 'livekit-client';

import {
  DEFAULT_AUDIO_CAPTURE_OPTIONS,
  describeVoiceDisconnect,
  normalizeConnectError,
  normalizeMicrophoneError,
  parseLiveKitIdentity,
  type VoiceDisconnectKind,
  type VoiceIdentity,
} from '@/lib/voice';
import type { CallTicket } from '@/types/bridge';

import {
  INITIAL_VOICE_MEDIA_STATE,
  type VoiceAudioCaptureOptions,
  type VoiceMediaAdapter,
  type VoiceMediaListener,
  type VoiceMediaSessionState,
} from './voice-media-types';

export * from './voice-media-types';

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
  track: RemoteTrack;
  elements: HTMLMediaElement[];
}

class WebLiveKitVoiceAdapter implements VoiceMediaAdapter {
  readonly available = true;
  readonly unavailableReason = null;
  readonly defaultCaptureOptions: VoiceAudioCaptureOptions = {
    ...DEFAULT_AUDIO_CAPTURE_OPTIONS,
  };

  private state: VoiceMediaSessionState = { ...INITIAL_VOICE_MEDIA_STATE };
  private readonly listeners = new Set<VoiceMediaListener>();
  private room: Room | null = null;
  private connectSeq = 0;
  private desiredMicEnabled = false;
  private captureOptions: VoiceAudioCaptureOptions = {
    ...DEFAULT_AUDIO_CAPTURE_OPTIONS,
  };
  private micOpChain: Promise<boolean> = Promise.resolve(false);
  private audioContainer: HTMLDivElement | null = null;
  private readonly attachedAudio = new Map<string, AttachedAudioEntry>();

  getState = (): VoiceMediaSessionState => this.state;

  subscribe = (listener: VoiceMediaListener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private updateState(patch: Partial<VoiceMediaSessionState>): void {
    const next: VoiceMediaSessionState = { ...this.state, ...patch };
    this.state = next;
    for (const listener of this.listeners) {
      listener(next);
    }
  }

  private ensureAudioContainer(): HTMLDivElement | null {
    if (typeof document === 'undefined' || !document.body) return null;
    if (this.audioContainer && this.audioContainer.isConnected) {
      return this.audioContainer;
    }
    const container = document.createElement('div');
    container.setAttribute('data-bridge-voice-audio', 'true');
    container.setAttribute('aria-hidden', 'true');
    container.style.position = 'fixed';
    container.style.left = '-9999px';
    container.style.width = '1px';
    container.style.height = '1px';
    container.style.overflow = 'hidden';
    container.style.pointerEvents = 'none';
    document.body.appendChild(container);
    this.audioContainer = container;
    return container;
  }

  private cleanupAudioContainerIfEmpty(): void {
    if (this.attachedAudio.size === 0 && this.audioContainer) {
      this.audioContainer.remove();
      this.audioContainer = null;
    }
  }

  private audioTrackKey(track: RemoteTrack, participantIdentity: string): string {
    return track.sid || `${participantIdentity}:${track.mediaStreamTrack?.id || 'audio'}`;
  }

  private attachRemoteAudioTrack(track: RemoteTrack, participantIdentity: string): void {
    if (track.kind !== Track.Kind.Audio) return;
    const key = this.audioTrackKey(track, participantIdentity);
    if (this.attachedAudio.has(key)) return;

    const container = this.ensureAudioContainer();
    if (!container) return;

    const element = track.attach();
    element.autoplay = true;
    element.setAttribute('playsinline', '');
    container.appendChild(element);
    this.attachedAudio.set(key, {
      participantIdentity,
      track,
      elements: [element],
    });
    // Autoplay refusal is surfaced via RoomEvent.AudioPlaybackStatusChanged.
    void element.play().catch(() => {});
  }

  private detachRemoteAudioTrack(track: RemoteTrack, participantIdentity: string): void {
    const key = this.audioTrackKey(track, participantIdentity);
    const entry = this.attachedAudio.get(key);
    if (entry) {
      for (const el of entry.elements) {
        track.detach(el);
        el.remove();
      }
      this.attachedAudio.delete(key);
    } else {
      for (const el of track.detach()) {
        el.remove();
      }
    }
    this.cleanupAudioContainerIfEmpty();
  }

  private detachParticipantAudio(participantIdentity: string): void {
    for (const [key, entry] of this.attachedAudio.entries()) {
      if (entry.participantIdentity !== participantIdentity) continue;
      for (const el of entry.elements) {
        entry.track.detach(el);
        el.remove();
      }
      this.attachedAudio.delete(key);
    }
    this.cleanupAudioContainerIfEmpty();
  }

  private detachAllAudio(): void {
    for (const entry of this.attachedAudio.values()) {
      for (const el of entry.elements) {
        entry.track.detach(el);
        el.remove();
      }
    }
    this.attachedAudio.clear();
    this.cleanupAudioContainerIfEmpty();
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
    this.detachAllAudio();
    if (!target) return;
    try {
      await target.disconnect(true);
    } catch {
      // Best-effort cleanup when closing or replacing a LiveKit session.
    }
  }

  connect = async (
    ticket: CallTicket,
    options?: Partial<VoiceAudioCaptureOptions>,
  ): Promise<void> => {
    if (typeof window === 'undefined' || typeof navigator === 'undefined') {
      throw new Error('Browser audio is unavailable outside a browser window.');
    }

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

    const room = new Room({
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

    try {
      // Pass ticket.token strictly into LiveKit connect; never retain or log it.
      await room.connect(ticket.url, ticket.token, { autoSubscribe: true });
    } catch (err) {
      if (this.room === room) {
        this.room = null;
      }
      this.detachAllAudio();
      try {
        await room.disconnect(true);
      } catch {
        // Ignore teardown error after failed connect.
      }
      if (seq !== this.connectSeq) return;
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
      throw new Error(message);
    }

    if (seq !== this.connectSeq || this.room !== room) {
      await this.tearDownRoom(room);
      return;
    }

    this.attachExistingRemoteAudio(room);
    await room.startAudio().catch(() => {});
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
    this.connectSeq += 1;
    this.desiredMicEnabled = false;
    const active = this.room;
    this.room = null;
    this.updateState({ ...INITIAL_VOICE_MEDIA_STATE });
    await this.tearDownRoom(active);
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
      await room.startAudio();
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

export const voiceMediaAdapter: VoiceMediaAdapter = new WebLiveKitVoiceAdapter();
