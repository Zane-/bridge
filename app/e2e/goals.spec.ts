import { expect, type Page } from '@playwright/test';

import { signIn, test } from './fixtures';

const tab = (page: Page, name: string) =>
  page.getByRole('tab', { name: new RegExp(`^${name}\\b`) }).first();

test('creates a qualitative checklist goal with Every 6h cadence and opens its Goal Thread', async ({
  page,
  hub,
}) => {
  await signIn(page, hub);
  await page.goto(`${hub.url}/board`);
  await tab(page, 'Goals').click();

  await page.getByRole('button', { name: 'New Goal' }).first().click();
  await expect(page.getByText('New Goal').first()).toBeVisible();

  await page
    .getByPlaceholder('e.g. Make Bridge MCP 100× faster')
    .fill('Polish editor responsiveness');
  await page
    .getByPlaceholder('What outcome should agents work toward, and what stays fixed?')
    .fill('Keep frame pacing smooth and input latency tight across views.');
  await page.getByRole('button', { name: 'Qualitative checklist' }).click();
  await page
    .getByPlaceholder('Deny-by-default manifest live\nRemote runner verified over Tailscale')
    .fill('Zero dropped input frames\nConsistent 60fps scroll');
  await page.getByRole('button', { name: 'Every 6h' }).click();

  // Submit the draft goal.
  await page.getByRole('button', { name: 'Create goal' }).click();

  // Lands on the created goal's detail page with Every 6h badge, checklist, and Goal Thread button.
  await expect(page.getByText('Polish editor responsiveness').first()).toBeVisible();
  await expect(page.getByText('Every 6h').first()).toBeVisible();
  await expect(page.getByText('Zero dropped input frames').first()).toBeVisible();

  // Verify persistence on the hub with canonical `every_6h` cadence.
  const listRes = await page.request.get(`${hub.url}/api/projects/smoke/goals`);
  expect(listRes.ok()).toBe(true);
  const goals = (await listRes.json()) as {
    id: string;
    title: string;
    checkin_cadence: string;
    thread_id?: string | null;
  }[];
  const created = goals.find((g) => g.title === 'Polish editor responsiveness');
  expect(created).toBeTruthy();
  expect(created?.checkin_cadence).toBe('every_6h');
  expect(created?.thread_id).toBeTruthy();

  // Open the goal's dedicated conversation thread straight from the detail view.
  await page
    .getByRole('button', { name: 'Open discussion thread for Polish editor responsiveness' })
    .click();
  await expect(page).toHaveURL(new RegExp(`/thread/${created!.thread_id}$`));
});

test('crafts a goal with multiple agents in a dedicated Goals conversation thread', async ({
  page,
  hub,
}) => {
  await signIn(page, hub);
  for (const agent of [
    { agent_id: 'dev-a', display_name: 'Agent A' },
    { agent_id: 'dev-b', display_name: 'Agent B' },
  ]) {
    const res = await page.request.post(`${hub.url}/api/agents`, { data: agent });
    expect(res.ok()).toBe(true);
  }

  await page.goto(`${hub.url}/board`);
  await tab(page, 'Goals').click();

  // Main page keeps a single "New Goal" entry point; collaborative crafting lives in the modal tab.
  await expect(page.getByRole('button', { name: 'Craft goal with agents' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Craft with Agents' })).toHaveCount(0);
  await page.getByRole('button', { name: 'New Goal' }).first().click();
  await page.getByRole('tab', { name: 'With Agents' }).click();
  await expect(page.getByText('Craft & agree in a conversation').first()).toBeVisible();

  // First agent is pre-selected; toggle the second agent on to collaborate with multiple agents.
  const boxA = page.getByRole('checkbox', { name: /^Agent A\b/ });
  const boxB = page.getByRole('checkbox', { name: /^Agent B\b/ });
  await expect(boxA).toBeChecked();
  await expect(boxB).not.toBeChecked();
  await boxB.click();
  await expect(boxB).toBeChecked();
  await expect(page.getByText('(2 selected)').first()).toBeVisible();

  await page
    .getByPlaceholder(/Make the core editor feel ultra responsive/i)
    .fill('Make the core editor feel ultra responsive across desktop and mobile.');
  await page
    .getByPlaceholder('e.g. Cut API latency 10×')
    .fill('Ultra-responsive editor');
  await page.getByRole('button', { name: 'Qualitative checklist' }).click();

  await page.getByRole('button', { name: /Craft Goal with @/ }).click();

  // Navigates straight into the newly created Goals forum thread mentioning both agents.
  await expect(page).toHaveURL(/\/thread\/[^/?#]+$/);
  await expect(page.getByText('Goal: Ultra-responsive editor').first()).toBeVisible();
  await expect(page.getByText(/@dev-a/).first()).toBeVisible();
  await expect(page.getByText(/@dev-b/).first()).toBeVisible();

  // Confirm the server created a `goals` category thread with explicit mentions for both agents.
  const threadsRes = await page.request.get(`${hub.url}/api/threads?project=smoke&category=goals`);
  expect(threadsRes.ok()).toBe(true);
  const threads = (await threadsRes.json()) as { id: string; title: string; body: string }[];
  const craftThread = threads.find((t) => t.title === 'Goal: Ultra-responsive editor');
  expect(craftThread).toBeTruthy();
  expect(craftThread?.body).toContain('@dev-a');
  expect(craftThread?.body).toContain('@dev-b');
  expect(craftThread?.body).not.toContain('@all');
  expect(craftThread?.body).toContain('bridge_goal_upsert');
});
