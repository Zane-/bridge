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

  // Open Goal Settings to edit daily turn budget and confirm it is titled Goal Settings.
  await page.getByRole('button', { name: 'Goal settings' }).click();
  await expect(page.getByText('Goal Settings').first()).toBeVisible();
  await expect(page.getByText('Goal Autonomy')).toHaveCount(0);
  await page.getByRole('textbox', { name: 'Daily turn budget' }).fill('45');
  await page.getByRole('button', { name: 'Save goal settings' }).click();
  await expect(page.getByText('45 turns / day (UTC) · daily turn budget').first()).toBeVisible();

  // Activate the goal and confirm Round 1 check-in kicks off automatically.
  await page.getByRole('button', { name: 'Activate Goal' }).click();
  await expect(page.getByRole('button', { name: /Run check-in for Polish editor responsiveness/ })).toBeVisible();
  await expect
    .poll(async () => {
      const res = await page.request.get(`${hub.url}/api/goals/${created!.id}/checkins`);
      if (!res.ok()) return 0;
      const rows = (await res.json()) as { round_number: number }[];
      return rows.length;
    })
    .toBe(1);

  // Create and link an in-progress work item, then return to Goals list and verify the card shows active work.
  const itemRes = await page.request.post(`${hub.url}/api/items`, {
    data: {
      project_slug: 'smoke',
      title: 'Optimize brush frame pacing',
      kind: 'task',
      status: 'in_progress',
      priority: 'P1',
    },
  });
  expect(itemRes.ok()).toBe(true);
  const linkedItem = (await itemRes.json()) as { id: string };
  const linkRes = await page.request.post(`${hub.url}/api/goals/${created!.id}/links`, {
    data: { target_kind: 'item', target_id: linkedItem.id },
  });
  expect(linkRes.ok()).toBe(true);

  await page.getByRole('button', { name: 'All Goals' }).click();
  await expect(page.getByText('45 turns/day').first()).toBeVisible();
  await expect(page.getByText('1 in progress').first()).toBeVisible();
  await expect(page.getByText('Optimize brush frame pacing').first()).toBeVisible();

  // Re-open the goal detail and open its dedicated conversation thread.
  await page.getByRole('button', { name: 'Open goal Polish editor responsiveness' }).click();
  await page
    .getByRole('button', { name: 'Open discussion thread for Polish editor responsiveness' })
    .click();
  await expect(page).toHaveURL(new RegExp(`/thread/${created!.thread_id}$`));
});

test('crafts a goal with multiple agents as a Goals draft card hidden from Threads', async ({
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
  await expect(page.getByText('Craft & agree in a draft session').first()).toBeVisible();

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

  // Navigates straight into the newly created draft session mentioning both agents.
  await expect(page).toHaveURL(/\/thread\/[^/?#]+$/);
  await expect(page.getByText('Goal Draft').first()).toBeVisible();
  await expect(page.getByText('Goal: Ultra-responsive editor').first()).toBeVisible();
  await expect(page.locator('text=/@dev-a/ >> visible=true').first()).toBeVisible();
  await expect(page.locator('text=/@dev-b/ >> visible=true').first()).toBeVisible();

  // Confirm the server tagged the draft session with `goal-draft` and excluded it from chat search.
  const threadsRes = await page.request.get(`${hub.url}/api/threads?project=smoke&category=goals`);
  expect(threadsRes.ok()).toBe(true);
  const threads = (await threadsRes.json()) as {
    id: string;
    title: string;
    body: string;
    tags: string[];
  }[];
  const craftThread = threads.find((t) => t.title === 'Goal: Ultra-responsive editor');
  expect(craftThread).toBeTruthy();
  expect(craftThread?.tags).toContain('goal-draft');
  expect(craftThread?.body).toContain('@dev-a');
  expect(craftThread?.body).toContain('@dev-b');
  expect(craftThread?.body).not.toContain('@all');
  expect(craftThread?.body).toContain('bridge_goal_upsert');

  const searchRes = await page.request.get(
    `${hub.url}/api/search?project=smoke&q=${encodeURIComponent('Ultra-responsive editor')}`,
  );
  expect(searchRes.ok()).toBe(true);
  const searchPayload = (await searchRes.json()) as { hits: unknown[] };
  expect(searchPayload.hits).toHaveLength(0);

  // Visit Chat -> Threads and confirm the ephemeral draft session is hidden from Threads.
  await page.goto(`${hub.url}/chat`);
  await tab(page, 'Threads').click();
  await expect(page.getByText('Goal: Ultra-responsive editor')).toHaveCount(0);
  await expect(page.getByText('Ultra-responsive editor')).toHaveCount(0);

  // Visit Work -> Goals and confirm it shows as a Draft card right in the main Goals tab.
  await page.goto(`${hub.url}/board`);
  await tab(page, 'Goals').click();
  await expect(page.getByText('Ultra-responsive editor').first()).toBeVisible();
  await expect(page.getByText('With Agents').first()).toBeVisible();
  await expect(page.getByText('Continue').first()).toBeVisible();

  // Tapping the Draft card reopens the collaborative session.
  await page.getByRole('button', { name: 'Continue crafting goal Ultra-responsive editor' }).click();
  await expect(page).toHaveURL(new RegExp(`/thread/${craftThread!.id}$`));

  // Back in Goals, discarding an ephemeral draft session removes its card cleanly.
  await page.goto(`${hub.url}/board`);
  await tab(page, 'Goals').click();
  await page.getByRole('button', { name: 'Discard goal draft Ultra-responsive editor' }).click();
  await expect(page.getByText('Discard this draft session?').first()).toBeVisible();
  await page
    .getByRole('button', { name: 'Confirm discard goal draft Ultra-responsive editor' })
    .click();
  await expect(page.getByText('Ultra-responsive editor')).toHaveCount(0);

  // Start a second draft session and promote it into a real goal; verify the draft session is
  // archived and a dedicated visible tracking thread appears in Chat -> Threads.
  const draftRes = await page.request.post(`${hub.url}/api/threads`, {
    data: {
      project_slug: 'smoke',
      title: 'Goal: Crisp frame pacing',
      category: 'goals',
      body: "@dev-a Let's craft and agree on a new goal for **Smoke** (`smoke`) in this thread.",
      tags: ['goal', 'goal-draft'],
    },
  });
  expect(draftRes.ok()).toBe(true);
  const secondDraft = (await draftRes.json()) as { id: string };

  const promotedRes = await page.request.post(`${hub.url}/api/projects/smoke/goals`, {
    data: {
      title: 'Crisp frame pacing',
      statement: 'Hold 120fps across desktop and mobile rendering.',
      kind: 'checklist',
      status: 'draft',
      thread_id: secondDraft.id,
      checklist: [{ text: 'Zero dropped frames under load' }],
    },
  });
  expect(promotedRes.ok()).toBe(true);
  const promotedGoal = (await promotedRes.json()) as {
    id: string;
    title: string;
    thread_id?: string | null;
  };
  expect(promotedGoal.thread_id).toBeTruthy();
  expect(promotedGoal.thread_id).not.toBe(secondDraft.id);

  // Superseded draft session is archived; Goals shows the real goal card and no With Agents draft card.
  const afterThreadsRes = await page.request.get(`${hub.url}/api/threads?project=smoke&category=goals`);
  expect(afterThreadsRes.ok()).toBe(true);
  const afterThreads = (await afterThreadsRes.json()) as {
    id: string;
    title: string;
    archived_at?: string | null;
    tags: string[];
  }[];
  const archivedDraft = afterThreads.find((t) => t.id === secondDraft.id);
  expect(archivedDraft?.archived_at).toBeTruthy();
  const trackingThread = afterThreads.find((t) => t.id === promotedGoal.thread_id);
  expect(trackingThread?.title).toBe('Crisp frame pacing');
  expect(trackingThread?.archived_at).toBeFalsy();
  expect(trackingThread?.tags).toContain('goal');
  expect(trackingThread?.tags).not.toContain('goal-draft');

  await page.goto(`${hub.url}/board`);
  await tab(page, 'Goals').click();
  await expect(page.getByText('Crisp frame pacing').first()).toBeVisible();
  await expect(page.getByText('With Agents')).toHaveCount(0);

  // The dedicated tracking thread is visible in Chat -> Threads for updates and conversations.
  await page.goto(`${hub.url}/chat`);
  await tab(page, 'Threads').click();
  await expect(page.getByText('Crisp frame pacing').first()).toBeVisible();
});
