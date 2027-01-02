import assert from 'node:assert/strict';
import test from 'node:test';

import {
  computeRmsAudioLevel,
  computeSymmetricBarHeights,
  formatDictationError,
  formatDictationTimer,
  joinTranscriptChunks,
  mergeDictationTranscript,
} from '../app/src/lib/dictation.ts';

test('joinTranscriptChunks separates words across speech segments without breaking punctuation', () => {
  assert.equal(joinTranscriptChunks(['hello', 'world']), 'hello world');
  assert.equal(joinTranscriptChunks(['  hello  ', '', 'world', '!']), 'hello world!');
  assert.equal(joinTranscriptChunks(['check', 'PR #48', ',', 'looks good']), 'check PR #48, looks good');
  assert.equal(joinTranscriptChunks([]), '');
});

test('mergeDictationTranscript joins base, finalized, and interim cleanly without double spaces', () => {
  assert.deepEqual(mergeDictationTranscript('', 'hello world', 'how are'), {
    displayText: 'hello world how are',
    committedText: 'hello world',
    hasDictatedContent: true,
  });

  // Appending onto existing draft inserts a single space when needed.
  assert.deepEqual(mergeDictationTranscript('@claude-dev check #48', 'looks good', ''), {
    displayText: '@claude-dev check #48 looks good',
    committedText: '@claude-dev check #48 looks good',
    hasDictatedContent: true,
  });

  // Preserves trailing space or newline without doubling whitespace.
  assert.deepEqual(mergeDictationTranscript('Line one\n', 'line two', ''), {
    displayText: 'Line one\nline two',
    committedText: 'Line one\nline two',
    hasDictatedContent: true,
  });

  // Attaches standalone punctuation directly without a stray space.
  assert.deepEqual(mergeDictationTranscript('Ship it', '!', ''), {
    displayText: 'Ship it!',
    committedText: 'Ship it!',
    hasDictatedContent: true,
  });

  // Empty dictation keeps base untouched and marks hasDictatedContent false.
  assert.deepEqual(mergeDictationTranscript('existing draft', '   ', ''), {
    displayText: 'existing draft',
    committedText: 'existing draft',
    hasDictatedContent: false,
  });
});

test('computeRmsAudioLevel maps silence to 0 and loud waves near 1', () => {
  assert.equal(computeRmsAudioLevel([]), 0);

  const silence = new Uint8Array(128).fill(128);
  assert.equal(computeRmsAudioLevel(silence), 0);

  const quietSpeech = new Uint8Array(128);
  for (let i = 0; i < quietSpeech.length; i += 1) {
    quietSpeech[i] = Math.round(128 + Math.sin(i * 0.4) * 10);
  }
  const quietLevel = computeRmsAudioLevel(quietSpeech);
  assert.ok(quietLevel > 0.1 && quietLevel < 0.65, `quiet level was ${quietLevel}`);

  const loudSpeech = new Uint8Array(128);
  for (let i = 0; i < loudSpeech.length; i += 1) {
    loudSpeech[i] = Math.round(128 + Math.sin(i * 0.4) * 48);
  }
  const loudLevel = computeRmsAudioLevel(loudSpeech);
  assert.ok(loudLevel > quietLevel && loudLevel <= 1, `loud level was ${loudLevel}`);
});

test('computeSymmetricBarHeights produces center-weighted mirrored bars within [0.16, 1]', () => {
  const bars = computeSymmetricBarHeights(0.85, 0.9, 7);
  assert.equal(bars.length, 7);
  for (const h of bars) {
    assert.ok(h >= 0.16 && h <= 1, `bar height out of bounds: ${h}`);
  }
  // Exact mirror symmetry across center index.
  assert.ok(Math.abs(bars[0] - bars[6]) < 1e-9);
  assert.ok(Math.abs(bars[1] - bars[5]) < 1e-9);
  assert.ok(Math.abs(bars[2] - bars[4]) < 1e-9);
  // Center bar dominates edges due to Gaussian weighting.
  assert.ok(bars[3] > bars[0]);
});

test('formatDictationError and formatDictationTimer return friendly user copy', () => {
  assert.match(formatDictationError('not-allowed'), /permission denied/i);
  assert.match(formatDictationError('audio-capture'), /microphone/i);
  assert.match(formatDictationError('unsupported'), /not supported/i);
  assert.match(formatDictationError(undefined), /stopped/i);

  assert.equal(formatDictationTimer(0), '0:00');
  assert.equal(formatDictationTimer(7), '0:07');
  assert.equal(formatDictationTimer(65), '1:05');
  assert.equal(formatDictationTimer(-5), '0:00');
});
