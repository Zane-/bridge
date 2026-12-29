/// <reference types="node" />

import { existsSync } from 'node:fs';
import path from 'node:path';

import { expect, type Locator, type Page, test as base } from '@playwright/test';

import { type Hub, startHub } from './hub';

const WEB_DIR = path.join(__dirname, '../node_modules/.cache/bridge-e2e/web');
const HUB_ROUTE = /^\/(api|mcp|health)(\/|$)/;

const test = base.extend<{ crashes: string[] }, { hub: Hub }>({
  hub: [
    async ({}, use) => {
      const hub = await startHub();
      await use(hub);
      await hub.stop();
    },
    { scope: 'worker' },
  ],

  /**
   * Uncaught errors seen by the page. A React render crash is one of these: it unmounts the app
   * and leaves a blank page. Checked after every test, so no test has to remember to.
   */
  crashes: [
    async ({ page }, use) => {
      const crashes: string[] = [];
      page.on('pageerror', (err) => crashes.push(err.stack || err.message));
      await use(crashes);
      expect(crashes, 'uncaught errors in the page').toEqual([]);
    },
    { auto: true },
  ],

  /**
   * The hub embeds the committed app/dist, which pull requests leave alone, so testing that copy
   * would test old code. Serve the fresh build at the hub's own address instead; API calls and
   * the event stream still go to the hub.
   */
  page: async ({ page, hub }, use) => {
    if (!existsSync(path.join(WEB_DIR, 'index.html'))) {
      throw new Error('No web build to test. Run: npm run test:e2e');
    }
    await page.route('**/*', async (route) => {
      const url = new URL(route.request().url());
      if (url.origin !== hub.url) return route.abort();
      if (HUB_ROUTE.test(url.pathname)) return route.fallback();
      const file = path.join(WEB_DIR, decodeURIComponent(url.pathname));
      if (url.pathname !== '/' && existsSync(file)) return route.fulfill({ path: file });
      if (path.extname(url.pathname)) return route.fulfill({ status: 404 });
      return route.fulfill({ path: path.join(WEB_DIR, 'index.html') });
    });
    await use(page);
  },
});

async function signIn(page: Page, hub: Hub) {
  const res = await page.request.post(`${hub.url}/api/auth/session`, {
    data: { token: hub.token },
  });
  expect(res.ok(), `sign-in returned ${res.status()}`).toBe(true);
}

/** A primary tab. Its name may gain a badge count, so only the start is matched. */
const tab = (page: Page, name: string) =>
  page.getByRole('tab', { name: new RegExp(`^${name}\\b`) }).first();

/** The channel composer: a contenteditable on web, labelled with its placeholder. */
const composer = (page: Page) => page.getByLabel(/^Message #/);

test('sign in, chat, send, open the board, open an item', async ({ page, hub }) => {
  await page.goto(hub.url);
  await page.getByPlaceholder('brg_...').fill(hub.token);
  await page.getByRole('button', { name: /^(Sign in|Connect) to Bridge$/ }).click();

  await tab(page, 'Chat').click();
  const message = 'Hello from the browser smoke test';
  await composer(page).click();
  await page.keyboard.type(message);
  await page.getByRole('button', { name: 'Send message' }).click();
  // Cleared first, so that the text found next is the message and not the draft.
  await expect(composer(page)).toHaveText('');
  await expect(page.getByText(message).first()).toBeVisible();
  // The bubble may be optimistic; the hub is the proof that it was sent.
  await expect
    .poll(async () => {
      const res = await page.request.get(`${hub.url}/api/messages?project=smoke&limit=50`);
      return res.text();
    })
    .toContain(message);

  await tab(page, 'Work').click();
  await tab(page, 'Board').click();
  // The Tasks list, which opens first, has the same card. A column heading proves the switch.
  await expect(
    page.getByText('Ready', { exact: true }).filter({ visible: true }).first(),
  ).toBeVisible();
  await page.getByText(hub.itemTitle).filter({ visible: true }).first().click();
  await expect(page).toHaveURL(new RegExp(`/item/${hub.itemId}$`));
  await expect(page.getByText(hub.itemBody)).toBeVisible();
});

test('review findings are marked fixed or dismissed and leave the merge card', async ({
  page,
  hub,
}) => {
  await signIn(page, hub);
  const post = async (route: string, data: unknown) => {
    const res = await page.request.post(`${hub.url}${route}`, { data });
    expect(res.ok(), `${route} returned ${res.status()}`).toBe(true);
    return res.json();
  };
  const head_sha = 'a'.repeat(40);
  const pr = await post('/api/items', {
    project_slug: 'smoke',
    title: 'Pull request with findings',
    kind: 'pr',
    status: 'in_review',
    pr_number: 8,
    head_sha,
  });
  const finding = (summary: string) => ({ severity: 'high', file_line: 'src/a.ts:1', summary });
  await post(`/api/items/${pr.id}/reviews`, {
    head_sha,
    verdict: 'changes_requested',
    summary: 'Two things to look at',
    findings: [finding('Leaks a handle'), finding('Odd name')],
  });

  await page.goto(`${hub.url}/reviews`);
  await expect(page.getByText('2 open findings')).toBeVisible();

  await page.goto(`${hub.url}/item/${pr.id}`);
  await page.getByRole('button', { name: '2 open findings' }).click();
  await page.getByRole('button', { name: 'Mark fixed: Leaks a handle' }).click();
  await expect(page.getByText(/^Fixed by /)).toBeVisible();

  await page.getByRole('button', { name: 'Dismiss: Odd name' }).click();
  await expect(page.getByRole('button', { name: 'Dismiss finding' })).toBeDisabled();
  await page.getByLabel('Why dismiss this finding?').fill('Matches the other files');
  await page.getByRole('button', { name: 'Dismiss finding' }).click();
  await expect(page.getByText(/^Dismissed by .*Matches the other files$/)).toBeVisible();

  // Saved on the hub, not only on screen.
  await page.reload();
  await expect(page.getByText('Changes requested').first()).toBeVisible();
  await expect(page.getByText(/open findings?$/)).toHaveCount(0);
});

/** Every route, opened by its own address, and something only that screen shows. */
const SCREENS: {
  name: string;
  path: (hub: Hub) => string;
  shows: (page: Page, hub: Hub) => Locator;
}[] = [
  { name: 'activity', path: () => '/', shows: (page) => page.getByText(/^agent status$/i) },
  { name: 'chat', path: () => '/chat', shows: composer },
  { name: 'reviews', path: () => '/reviews', shows: (page, hub) => page.getByText(hub.prTitle) },
  { name: 'work', path: () => '/board', shows: (page, hub) => page.getByText(hub.itemTitle) },
  {
    name: 'item',
    path: (hub) => `/item/${hub.itemId}`,
    shows: (page, hub) => page.getByText(hub.itemBody),
  },
  {
    name: 'thread',
    path: (hub) => `/thread/${hub.threadId}`,
    shows: (page, hub) => page.getByText(hub.threadBody),
  },
  {
    name: 'new thread',
    path: () => '/new-thread',
    shows: (page) => page.getByText('OPENING POST', { exact: false }),
  },
  { name: 'settings', path: () => '/hub', shows: (page) => page.getByText('Hub Status') },
  {
    name: 'run inspector',
    path: () => '/run-inspector?id=none',
    shows: (page) => page.getByText('Run Inspector'),
  },
];

for (const screen of SCREENS) {
  test(`the ${screen.name} screen loads`, async ({ page, hub }) => {
    await signIn(page, hub);
    await page.goto(hub.url + screen.path(hub));
    const content = screen.shows(page, hub).filter({ visible: true }).first();
    await expect(content).toBeVisible();
    // Screens keep loading data after the first paint. Give a late crash time to blank the page.
    await page.waitForTimeout(500);
    await expect(content).toBeVisible();
  });
}
