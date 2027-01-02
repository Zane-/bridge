import { expect, type Page } from '@playwright/test';

import { composer, signIn, test } from './fixtures';
import type { Hub } from './hub';

interface MockSpeechChunk {
  transcript: string;
  isFinal: boolean;
  alternatives?: string[];
}

interface MockSpeechController {
  emitResult: (chunks: MockSpeechChunk[]) => void;
  finish: () => void;
  activeCount: () => number;
}

/**
 * Installs a deterministic mock `window.SpeechRecognition` before page navigation so E2E
 * tests can exercise live streaming interim/final dictation, N-best alternatives, cancel,
 * Layer-2 polish/Undo, and mid-dictation send.
 */
async function installMockSpeechRecognition(page: Page) {
  await page.addInitScript(() => {
    const instances: {
      rec: FakeSpeechRecognition;
      running: boolean;
    }[] = [];

    class FakeSpeechRecognition {
      continuous = false;
      interimResults = false;
      maxAlternatives = 1;
      lang = 'en-US';
      onstart: (() => void) | null = null;
      onsoundstart: (() => void) | null = null;
      onspeechstart: (() => void) | null = null;
      onspeechend: (() => void) | null = null;
      onresult: ((ev: unknown) => void) | null = null;
      onerror: ((ev: unknown) => void) | null = null;
      onend: (() => void) | null = null;

      private entry: { rec: FakeSpeechRecognition; running: boolean };

      constructor() {
        this.entry = { rec: this, running: false };
        instances.push(this.entry);
      }

      start() {
        this.entry.running = true;
        setTimeout(() => {
          if (this.entry.running) {
            this.onstart?.();
          }
        }, 10);
      }

      stop() {
        if (!this.entry.running) return;
        this.entry.running = false;
        setTimeout(() => {
          this.onend?.();
        }, 10);
      }

      abort() {
        this.entry.running = false;
        this.onerror?.({ error: 'aborted' });
      }
    }

    (window as unknown as Record<string, unknown>).SpeechRecognition = FakeSpeechRecognition;
    (window as unknown as Record<string, unknown>).__bridgeMockSpeech = {
      emitResult(chunks: MockSpeechChunk[]) {
        const latest = instances[instances.length - 1];
        if (!latest || !latest.running) return;
        const rec = latest.rec;
        const results = chunks.map((c) => {
          const alts = [
            { transcript: c.transcript },
            ...(c.alternatives ?? []).map((t) => ({ transcript: t })),
          ];
          const arr = alts as unknown as {
            isFinal: boolean;
            length: number;
            [index: number]: { transcript: string };
          };
          arr.isFinal = c.isFinal;
          return arr;
        });
        rec.onspeechstart?.();
        rec.onresult?.({ resultIndex: 0, results });
      },
      finish() {
        const latest = instances[instances.length - 1];
        if (!latest) return;
        latest.rec.stop();
      },
      activeCount() {
        return instances.filter((i) => i.running).length;
      },
    } satisfies MockSpeechController;
  });
}

async function openChatWithMockSpeech(page: Page, hub: Hub) {
  await installMockSpeechRecognition(page);
  await signIn(page, hub);
  await page.goto(`${hub.url}/chat`);
  await expect(composer(page)).toBeVisible();
}

test('unified composer + menu, mode pill, and live dictation capsule work end to end', async ({
  page,
  hub,
}) => {
  await openChatWithMockSpeech(page, hub);

  // '+' menu holds Photo & Files without duplicating '@' or 'Aa' from the bottom row.
  await page.getByRole('button', { name: 'Add to message' }).click();
  await expect(page.getByRole('button', { name: 'Attach photo' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Attach files' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Insert @mention' })).toHaveCount(1);
  await expect(page.getByRole('button', { name: 'Formatting options' })).toHaveCount(1);
  await page.getByRole('button', { name: 'Dismiss menu' }).click();

  // Dedicated 'Aa' glyph button opens the formatting popover cleanly.
  await page.getByRole('button', { name: 'Formatting options' }).click();
  await expect(page.getByRole('checkbox', { name: 'Toggle bold formatting' })).toBeVisible();
  await page.getByRole('button', { name: 'Dismiss menu' }).click();

  // Mode pill switches turn mode cleanly.
  await page.getByRole('button', { name: 'Turn mode: Auto' }).click();
  await page.getByRole('radio', { name: /^Plan mode:/ }).click();
  await expect(page.getByRole('button', { name: 'Turn mode: Plan' })).toBeVisible();
  // Reset back to Auto so message body is plain.
  await page.getByRole('button', { name: 'Turn mode: Plan' }).click();
  await page.getByRole('radio', { name: /^Auto mode:/ }).click();

  // Pre-type a draft prefix so we can verify dictation appends and Discard restores it cleanly.
  await composer(page).click();
  await page.keyboard.type('Heads up:');

  // Start live dictation — Right Capsule expands with Symmetric Bars waveform + Discard button.
  await page.getByRole('button', { name: 'Start live dictation' }).click();
  const stopBtn = page.getByRole('button', { name: 'Stop live dictation' });
  await expect(stopBtn).toBeVisible();
  await expect(page.getByTestId('dictation-waveform')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Discard dictation' })).toBeVisible();

  // Verify the expanded capsule never overflows the viewport horizontally (including 390px phone).
  const box = await stopBtn.boundingBox();
  const vp = page.viewportSize();
  expect(box).not.toBeNull();
  expect(vp).not.toBeNull();
  expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual((vp?.width ?? 0) + 1);

  // Stream interim then finalized dictation text.
  await page.evaluate(() => {
    (window as unknown as { __bridgeMockSpeech: MockSpeechController }).__bridgeMockSpeech.emitResult(
      [{ transcript: 'waveform looks great', isFinal: false }],
    );
  });
  await expect(composer(page)).toHaveText('Heads up: waveform looks great');

  // Discard removes only the dictated segment and preserves the pre-typed draft.
  await page.getByRole('button', { name: 'Discard dictation' }).click();
  await expect(page.getByRole('button', { name: 'Start live dictation' })).toBeVisible();
  await expect(composer(page)).toHaveText('Heads up:');

  // Manual typing during active dictation cleanly ends dictation and preserves the user's edit.
  await page.getByRole('button', { name: 'Start live dictation' }).click();
  await expect(page.getByRole('button', { name: 'Stop live dictation' })).toBeVisible();
  await page.evaluate(() => {
    (window as unknown as { __bridgeMockSpeech: MockSpeechController }).__bridgeMockSpeech.emitResult(
      [{ transcript: 'drafted by voice', isFinal: false }],
    );
  });
  await expect(composer(page)).toHaveText('Heads up: drafted by voice');
  await composer(page).focus();
  await page.keyboard.press('End');
  await page.keyboard.type(' + typed');
  await expect(page.getByRole('button', { name: 'Start live dictation' })).toBeVisible();
  await expect(composer(page)).toHaveText('Heads up: drafted by voice + typed');

  // Clear draft before testing one-tap Send mid-dictation.
  await composer(page).click();
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+A' : 'Control+A');
  await page.keyboard.press('Backspace');
  await expect(composer(page)).toHaveText('');
  await page.keyboard.type('Heads up:');

  // Dictate again and send in one tap while live dictation is active.
  await page.getByRole('button', { name: 'Start live dictation' }).click();
  await expect(page.getByRole('button', { name: 'Stop live dictation' })).toBeVisible();
  await page.evaluate(() => {
    (window as unknown as { __bridgeMockSpeech: MockSpeechController }).__bridgeMockSpeech.emitResult(
      [{ transcript: 'shipping option two now', isFinal: true }],
    );
  });
  await expect(composer(page)).toHaveText('Heads up: shipping option two now');

  await page.getByRole('button', { name: 'Send message' }).click();
  await expect(composer(page)).toHaveText('');
  await expect(page.getByRole('button', { name: 'Start live dictation' })).toBeVisible();
  await expect(page.getByText('Heads up: shipping option two now').first()).toBeVisible();

  const remainingActive = await page.evaluate(() =>
    (window as unknown as { __bridgeMockSpeech: MockSpeechController }).__bridgeMockSpeech.activeCount(),
  );
  expect(remainingActive).toBe(0);
});

test('context-aware dictation disambiguates homophones, polishes with one-tap Undo, and respects manual edits', async ({
  page,
  hub,
}) => {
  const recordedPayloads: Array<Record<string, unknown>> = [];
  let requestCount = 0;

  let markFirstStarted = () => {};
  const firstStarted = new Promise<void>((resolve) => {
    markFirstStarted = resolve;
  });
  let releaseFirst = () => {};
  const firstGate = new Promise<void>((resolve) => {
    releaseFirst = resolve;
  });

  let markSecondStarted = () => {};
  const secondStarted = new Promise<void>((resolve) => {
    markSecondStarted = resolve;
  });
  let releaseSecond = () => {};
  const secondGate = new Promise<void>((resolve) => {
    releaseSecond = resolve;
  });
  let markSecondSettled = () => {};
  const secondSettled = new Promise<void>((resolve) => {
    markSecondSettled = resolve;
  });

  await page.route('**/api/dictation/polish', async (route) => {
    const req = route.request();
    if (req.method() !== 'POST') return route.fallback();
    requestCount += 1;
    const callIdx = requestCount;
    try {
      const body = req.postDataJSON() as Record<string, unknown>;
      recordedPayloads.push(body);
    } catch {
      recordedPayloads.push({});
    }

    if (callIdx === 1) {
      markFirstStarted();
      await firstGate;
      await route
        .fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            polished: 'check the main branch and run clippy',
            changed: true,
            source: 'llm',
            latency_ms: 42,
          }),
        })
        .catch(() => {});
      return;
    }

    markSecondStarted();
    await secondGate;
    try {
      await route
        .fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            polished: 'SHOULD NOT OVERWRITE MANUAL EDIT',
            changed: true,
            source: 'llm',
            latency_ms: 85,
          }),
        })
        .catch(() => {});
    } finally {
      markSecondSettled();
    }
  });

  try {
    await openChatWithMockSpeech(page, hub);

    // Pre-type a draft prefix so we verify Layer-2 polish replaces only the dictated segment.
    await composer(page).click();
    await page.keyboard.type('Note:');

    // 1. Layer-1 disambiguation: "check the Maine branch" -> "check the main branch" immediately.
    await page.getByRole('button', { name: 'Start live dictation' }).click();
    await expect(page.getByRole('button', { name: 'Stop live dictation' })).toBeVisible();
    await page.evaluate(() => {
      (window as unknown as { __bridgeMockSpeech: MockSpeechController }).__bridgeMockSpeech.emitResult(
        [
          {
            transcript: 'check the Maine branch',
            isFinal: true,
            alternatives: ['check the main branch'],
          },
        ],
      );
    });
    await expect(composer(page)).toHaveText('Note: check the main branch');

    // 2. Stop dictation -> immediate display (zero lag) + non-blocking Layer-2 polish + Undo pill.
    await page.getByRole('button', { name: 'Stop live dictation' }).click();
    await expect(page.getByRole('button', { name: 'Start live dictation' })).toBeVisible();
    await firstStarted;
    await expect(page.getByTestId('dictation-polish-refining')).toBeVisible();
    await expect(page.getByText('Refining…')).toBeVisible();
    await expect(composer(page)).toHaveText('Note: check the main branch');

    expect(recordedPayloads[0]?.raw_text).toBe('check the main branch');
    expect(recordedPayloads[0]?.draft_prefix).toBe('Note:');
    expect(Array.isArray(recordedPayloads[0]?.candidates)).toBe(true);
    expect((recordedPayloads[0]?.candidates as unknown[]).length).toBeGreaterThan(0);

    // Release Layer-2 polish response -> updates dictated segment while preserving prefix + shows Undo.
    releaseFirst();
    await expect(page.getByTestId('dictation-polish-refining')).toHaveCount(0);
    await expect(composer(page)).toHaveText('Note: check the main branch and run clippy');

    const undoBtn = page.getByRole('button', { name: 'Undo dictation polish' });
    await expect(undoBtn).toBeVisible();
    const undoBox = await undoBtn.boundingBox();
    const vp = page.viewportSize();
    expect(undoBox).not.toBeNull();
    expect(vp).not.toBeNull();
    expect((undoBox?.x ?? 0) + (undoBox?.width ?? 0)).toBeLessThanOrEqual((vp?.width ?? 0) + 1);

    // Clicking one-tap Undo restores the exact pre-polish text and dismisses the pill.
    await undoBtn.click();
    await expect(composer(page)).toHaveText('Note: check the main branch');
    await expect(undoBtn).toHaveCount(0);

    // 3. Manual edit while POST /api/dictation/polish is in flight cancels polish & is never overwritten.
    await composer(page).click();
    await page.keyboard.press(process.platform === 'darwin' ? 'Meta+A' : 'Control+A');
    await page.keyboard.press('Backspace');
    await expect(composer(page)).toHaveText('');

    await page.getByRole('button', { name: 'Start live dictation' }).click();
    await expect(page.getByRole('button', { name: 'Stop live dictation' })).toBeVisible();
    await page.evaluate(() => {
      (window as unknown as { __bridgeMockSpeech: MockSpeechController }).__bridgeMockSpeech.emitResult(
        [{ transcript: 'deploying build two', isFinal: true }],
      );
    });
    await expect(composer(page)).toHaveText('deploying build two');

    await page.getByRole('button', { name: 'Stop live dictation' }).click();
    await expect(page.getByRole('button', { name: 'Start live dictation' })).toBeVisible();
    await secondStarted;
    await expect(page.getByTestId('dictation-polish-refining')).toBeVisible();

    // User manually edits while the polish request is still in flight.
    await composer(page).focus();
    await page.keyboard.press('End');
    await page.keyboard.type(' right now');
    await expect(page.getByTestId('dictation-polish-refining')).toHaveCount(0);
    await expect(composer(page)).toHaveText('deploying build two right now');

    // Late polish response resolves -> must NOT overwrite the user's manual edit or show Undo.
    releaseSecond();
    await secondSettled;
    await page.waitForTimeout(100);
    await expect(composer(page)).toHaveText('deploying build two right now');
    await expect(page.getByRole('button', { name: 'Undo dictation polish' })).toHaveCount(0);
  } finally {
    releaseFirst();
    releaseSecond();
  }
});
