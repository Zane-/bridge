import { expect, type Page } from '@playwright/test';

import { signIn, test as base } from './fixtures';
import { type Hub, startHub } from './hub';
import { type StandInWorker, startWorker, VOICES } from './voice-worker';

const test = base.extend<{ worker: StandInWorker }, { hub: Hub }>({
  hub: [
    async ({}, use) => {
      const hub = await startHub({ voice: true });
      await use(hub);
      await hub.stop();
    },
    { scope: 'worker' },
  ],
  // A fixture, so its stream is closed even when the test fails.
  worker: async ({ hub }, use) => {
    const worker = await startWorker(hub);
    await use(worker);
    await worker.stop();
  },
});

const AGENTS = [
  { agent_id: 'planner-bot', display_name: 'Planner' },
  { agent_id: 'builder-bot', display_name: 'Builder' },
];

const bearer = (token: string) => ({ authorization: `Bearer ${token}` });

/** Registers the two agents and returns each one's token, for standing in as its runner. */
async function registerAgents(page: Page, hub: Hub): Promise<Record<string, string>> {
  const tokens: Record<string, string> = {};
  for (const agent of AGENTS) {
    const registered = await page.request.post(`${hub.url}/api/agents`, {
      headers: bearer(hub.token),
      data: agent,
    });
    expect(registered.ok(), await registered.text()).toBe(true);
    const created = await page.request.post(`${hub.url}/api/tokens`, {
      headers: bearer(hub.token),
      data: { name: agent.agent_id, agent_id: agent.agent_id, role: 'agent' },
    });
    expect(created.status(), await created.text()).toBe(201);
    tokens[agent.agent_id] = ((await created.json()) as { plaintext: string }).plaintext;
  }
  return tokens;
}

/** Counts what the page plays, and whether the browser let it. */
async function watchPlayback(page: Page) {
  await page.addInitScript(() => {
    const played: string[] = [];
    Object.assign(window, { __played: played });
    const play = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      return play.call(this).then(
        () => void played.push('ok'),
        (err: Error) => {
          played.push(err.name);
          throw err;
        },
      );
    };
  });
}

test('agent voices are chosen and heard, and a call shows its hand queue', async ({
  page,
  hub,
  worker,
}) => {
  test.setTimeout(90_000);
  await watchPlayback(page);
  await signIn(page, hub);
  const tokens = await registerAgents(page, hub);
  const visible = (text: string | RegExp) =>
    page.getByText(text, { exact: true }).filter({ visible: true });
  const button = (name: string) => page.getByRole('button', { name, exact: true });

  // Settings: each agent has its own voice.
  const voices = async () => {
    const res = await page.request.get(`${hub.url}/api/voice/agents`);
    expect(res.ok(), await res.text()).toBe(true);
    return (
      (await res.json()) as { agents: { agent_id: string; voice_id: string }[] }
    ).agents;
  };
  const given = await voices();
  const planner = given.findIndex((a) => a.agent_id === 'planner-bot');
  const builder = given.findIndex((a) => a.agent_id === 'builder-bot');
  expect(given[planner].voice_id).not.toBe(given[builder].voice_id);

  await page.goto(`${hub.url}/hub`);
  await visible('Voice Calls').first().click();
  for (const agent of [given[planner], given[builder]]) {
    await expect(visible(`${VOICES[agent.voice_id]} · picked automatically`)).toBeVisible();
  }

  // Choose a voice neither of them was given, and hear it.
  const spare = Object.keys(VOICES).find((id) => given.every((a) => a.voice_id !== id));
  const chosen = spare ?? 'bf_emma';
  await button('Change').nth(planner).click();
  await button(VOICES[chosen]).click();
  await expect(visible(new RegExp(`^${VOICES[chosen]} · chosen by you`))).toBeVisible();
  await button('Play sample').nth(planner).click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { __played: string[] }).__played))
    .toEqual(['ok']);
  expect(worker.previews).toEqual([{ voice_id: chosen }]);

  // A call with both agents in it.
  const started = await page.request.post(`${hub.url}/api/projects/smoke/calls`, { data: {} });
  expect(started.status(), await started.text()).toBe(201);
  const { id } = (await started.json()) as { id: string };
  const callRoute = `${hub.url}/api/calls/${id}`;
  const joined = await page.request.post(`${callRoute}/join`, { data: {} });
  expect(joined.ok(), await joined.text()).toBe(true);
  for (const { agent_id } of AGENTS) {
    const invited = await page.request.post(`${callRoute}/agents`, { data: { agent_id } });
    expect(invited.ok(), await invited.text()).toBe(true);
  }
  /** What an agent's runner hands in for the request its hand is waiting on. */
  const answer = async (agent: string, preview: string, text: string) => {
    const call = (await (await page.request.get(callRoute)).json()) as {
      hands: { agent_id: string; request_id: string }[];
    };
    const request_id = call.hands.find((h) => h.agent_id === agent)?.request_id;
    const res = await page.request.post(`${callRoute}/hand`, {
      headers: bearer(tokens[agent]),
      data: { request_id, preview, text },
    });
    expect(res.ok(), await res.text()).toBe(true);
  };
  const tab = (name: RegExp) => page.getByRole('tab', { name }).filter({ visible: true }).first();

  await page.goto(`${hub.url}/call/${id}`);
  await expect(visible('No agent has a hand up.')).toBeVisible();
  const initialCall = (await (await page.request.get(callRoute)).json()) as {
    health?: { router?: string };
  };
  expect(initialCall.health?.router).toBe('e2e-router');

  // Listening, then thinking once asked.
  await tab(/^Participants/).click();
  await expect(visible('Listening')).toHaveCount(2);
  await button('Ask planner-bot').click();
  await expect(visible('Thinking')).toHaveCount(1);
  await button('Ask builder-bot').click();
  await expect(visible('Thinking')).toHaveCount(2);
  await tab(/^Call$/).click();
  await expect(visible('2 waiting')).toBeVisible();
  await expect(visible('Preparing an answer')).toHaveCount(2);

  // The first answer is spoken, the second waits its turn.
  await tab(/^Participants/).click();
  await answer('planner-bot', 'The index is missing', 'The index on messages is missing.');
  await expect(visible('Speaking')).toHaveCount(1);
  await answer('builder-bot', 'Rebuild after the migration', 'Rebuild it after the migration.');
  await expect(visible('Up next')).toHaveCount(1);
  // Polled: the worker's stream may trail what the page has already shown.
  await expect
    .poll(() => worker.speeches.map((s) => [s.agent_id, s.voice_id]))
    .toEqual([['planner-bot', chosen]]);

  // Cut off: both are back as raised hands, the one that was waiting first.
  await button('Cut off speaking agent').click();
  await expect(visible('Hand up')).toHaveCount(2);
  await tab(/^Call$/).click();
  const waiting = visible('Rebuild after the migration');
  const cutOff = visible('The index is missing');
  await expect(waiting).toBeVisible();
  await expect(cutOff).toBeVisible();
  expect((await waiting.boundingBox())!.y).toBeLessThan((await cutOff.boundingBox())!.y);

  await button('Dismiss builder-bot').click();
  await expect(visible('1 waiting')).toBeVisible();
  await expect(waiting).toHaveCount(0);

  // Called on, it speaks what it had ready.
  await button('Call on planner-bot').click();
  await expect.poll(() => worker.speeches.length).toBe(2);
  expect(worker.speeches[1].agent_id).toBe('planner-bot');
});
