import type { RemoteTrack } from 'livekit-client';

import { LiveKitVoiceAdapter, type VoiceAudioPlatform } from './voice-media-room';
import type { VoiceMediaAdapter } from './voice-media-types';

export * from './voice-media-types';

/** Remote audio plays through hidden `<audio>` elements; the browser owns the device. */
function createBrowserAudio(): VoiceAudioPlatform {
  let container: HTMLDivElement | null = null;

  const ensureContainer = (): HTMLDivElement | null => {
    if (typeof document === 'undefined' || !document.body) return null;
    if (container && container.isConnected) return container;
    const created = document.createElement('div');
    created.setAttribute('data-bridge-voice-audio', 'true');
    created.setAttribute('aria-hidden', 'true');
    created.style.position = 'fixed';
    created.style.left = '-9999px';
    created.style.width = '1px';
    created.style.height = '1px';
    created.style.overflow = 'hidden';
    created.style.pointerEvents = 'none';
    document.body.appendChild(created);
    container = created;
    return created;
  };

  return {
    assertSupported: () => {
      if (typeof window === 'undefined' || typeof navigator === 'undefined') {
        throw new Error('Browser audio is unavailable outside a browser window.');
      }
    },
    acquire: async () => {},
    release: async () => {},
    reclaim: async () => {},
    attach: (track: RemoteTrack) => {
      const parent = ensureContainer();
      if (!parent) return null;
      const element = track.attach();
      element.autoplay = true;
      element.setAttribute('playsinline', '');
      parent.appendChild(element);
      // Autoplay refusal is surfaced via RoomEvent.AudioPlaybackStatusChanged.
      void element.play().catch(() => {});
      return () => {
        track.detach(element);
        element.remove();
        if (container && container.childElementCount === 0) {
          container.remove();
          container = null;
        }
      };
    },
    startPlayback: (room) => room.startAudio(),
  };
}

export const voiceMediaAdapter: VoiceMediaAdapter = new LiveKitVoiceAdapter(createBrowserAudio());
