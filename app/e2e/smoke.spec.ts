import { expect, type Locator, type Page } from '@playwright/test';

import { composer, signIn, test } from './fixtures';
import { type Hub } from './hub';

/** A primary tab. Its name may gain a badge count, so only the start is matched. */
const tab = (page: Page, name: string) =>
  page.getByRole('tab', { name: new RegExp(`^${name}\\b`) }).first();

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
