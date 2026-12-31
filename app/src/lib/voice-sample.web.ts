// Plays a voice sample in the browser, one at a time.

export const canPlayVoiceSamples = true;

let stopCurrent: (() => void) | null = null;

export async function playVoiceSample(wav: ArrayBuffer): Promise<void> {
  stopCurrent?.();
  const url = URL.createObjectURL(new Blob([wav], { type: 'audio/wav' }));
  const audio = new Audio(url);
  const stop = () => {
    audio.pause();
    URL.revokeObjectURL(url);
    if (stopCurrent === stop) stopCurrent = null;
  };
  stopCurrent = stop;
  audio.addEventListener('ended', stop, { once: true });
  try {
    await audio.play();
  } catch (err) {
    stop();
    throw err;
  }
}
