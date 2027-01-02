import { expect, type Page } from '@playwright/test';

import { signIn, test } from './fixtures';

const tab = (page: Page, name: string) =>
  page.getByRole('tab', { name: new RegExp(`^${name}\\b`) }).filter({ visible: true }).first();

const visibleText = (page: Page, text: string | RegExp) =>
  page.getByText(text).filter({ visible: true }).first();

test('creates a qualitative checklist goal on fullscreen /goal/:id with tabs, settings, work, meetings, and Goal Thread', async ({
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

  // Default autonomy mode on Create modal is Plan & Build with Crew Strategy Sync enabled.
  await expect(page.getByRole('tab', { name: 'Plan & Build' })).toHaveAttribute(
    'aria-selected',
    'true',
  );

  // Submit the draft goal and wait for navigation to the fullscreen /goal/:id route.
  await page.getByRole('button', { name: 'Create goal' }).click();
  await expect(page).toHaveURL(/\/goal\/[^/?#]+$/);
  await expect(visibleText(page, 'Polish editor responsiveness')).toBeVisible();
  await expect(visibleText(page, 'Every 6h')).toBeVisible();
  await expect(visibleText(page, 'Zero dropped input frames')).toBeVisible();
  await expect(tab(page, 'Overview')).toBeVisible();
  await expect(tab(page, 'Work')).toBeVisible();
  await expect(tab(page, 'Meetings')).toBeVisible();
  await expect(tab(page, 'Experiments')).toBeVisible();

  // Verify persistence on the hub with canonical `every_6h` cadence.
  const listRes = await page.request.get(`${hub.url}/api/projects/smoke/goals`);
  expect(listRes.ok()).toBe(true);
  const goals = (await listRes.json()) as {
    id: string;
    title: string;
    checkin_cadence: string;
    thread_id?: string | null;
    autonomy?: {
      autonomy_level?: string;
      auto_drive?: boolean;
      auto_resume_daily?: boolean;
      max_concurrent_tasks?: number;
    };
  }[];
  const created = goals.find((g) => g.title === 'Polish editor responsiveness');
  expect(created).toBeTruthy();
  expect(created?.checkin_cadence).toBe('every_6h');
  expect(created?.thread_id).toBeTruthy();
  await expect(page).toHaveURL(new RegExp(`/goal/${created!.id}$`));

  // Header actions stay tucked inside the top-right 3-dot menu directly left of Settings.
  const actionsBtn = page.getByRole('button', { name: 'Goal actions' });
  const settingsBtn = page.getByRole('button', { name: 'Goal settings' });
  await expect(actionsBtn).toBeVisible();
  await expect(settingsBtn).toBeVisible();
  const [actionsBox, settingsBox] = await Promise.all([
    actionsBtn.boundingBox(),
    settingsBtn.boundingBox(),
  ]);
  expect(actionsBox && settingsBox && actionsBox.x < settingsBox.x).toBe(true);
  await expect(page.getByRole('button', { name: 'Activate Goal' })).toHaveCount(0);
  await expect(
    page.getByRole('button', { name: 'Open discussion thread for Polish editor responsiveness' }),
  ).toHaveCount(0);

  // Open Goal Settings to inspect Autonomy Level, Goal Crew, and edit daily turn budget.
  await settingsBtn.click();
  await expect(page.getByText('Goal Settings').first()).toBeVisible();
  await expect(page.getByText('Goal Autonomy')).toHaveCount(0);
  await expect(page.getByText('AUTONOMY LEVEL').first()).toBeVisible();
  await expect(page.getByText('GOAL CREW').first()).toBeVisible();

  // Assign Agent A to Goal Crew and cycle role chip.
  const crewA = page.getByRole('checkbox', { name: 'Assign Agent A to goal crew' });
  await crewA.click();
  await expect(page.getByRole('button', { name: 'Role for Agent A: Lead' })).toBeVisible();
  await page.getByRole('button', { name: 'Role for Agent A: Lead' }).click();
  await expect(page.getByRole('button', { name: 'Role for Agent A: Builder' })).toBeVisible();

  await page.getByRole('textbox', { name: 'Daily turn budget' }).fill('45');
  await page.getByRole('button', { name: 'Save goal settings' }).click();
  await expect(page.getByText('45 turns / day (UTC) · daily turn budget').first()).toBeVisible();

  // Open the Goal actions dropdown menu to activate the goal, then confirm Round 1 check-in kicks off.
  await actionsBtn.click();
  await expect(
    page.getByRole('button', { name: 'Open discussion thread for Polish editor responsiveness' }),
  ).toBeVisible();
  await page.getByRole('button', { name: 'Activate Goal' }).click();
  await expect(page.getByRole('button', { name: 'Activate Goal' })).toHaveCount(0);
  // Active-goal actions remain hidden until the three-dot menu is opened.
  await expect(page.getByRole('button', { name: 'Start Meeting' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Plan Next Wave' })).toHaveCount(0);
  await expect(
    page.getByRole('button', { name: /Run check-in for Polish editor responsiveness/ }),
  ).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Pause' })).toHaveCount(0);

  // Re-open the Goal actions dropdown to verify active actions and inline Pause confirmation.
  await actionsBtn.click();
  await expect(page.getByRole('button', { name: 'Start Meeting' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Plan Next Wave' })).toBeVisible();
  await expect(
    page.getByRole('button', { name: /Run check-in for Polish editor responsiveness/ }),
  ).toBeVisible();
  await page.getByRole('button', { name: 'Pause' }).click();
  await expect(page.getByText('Pause this goal?')).toBeVisible();
  await page.getByRole('button', { name: 'Keep active' }).click();
  await expect(page.getByRole('button', { name: 'Pause' })).toBeVisible();
  await page
    .getByRole('button', { name: 'Dismiss goal actions menu' })
    .click({ position: { x: 16, y: 16 } });
  await expect(page.getByRole('button', { name: 'Start Meeting' })).toHaveCount(0);
  await expect
    .poll(async () => {
      const res = await page.request.get(`${hub.url}/api/goals/${created!.id}/checkins`);
      if (!res.ok()) return 0;
      const rows = (await res.json()) as { round_number: number }[];
      return rows.length;
    })
    .toBe(1);

  // Create and link an in-progress work item plus a milestone with a nested ready task.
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

  const msRes = await page.request.post(`${hub.url}/api/projects/smoke/milestones`, {
    data: { title: 'Input Latency Wave', status: 'active' },
  });
  expect(msRes.ok()).toBe(true);
  const linkedMs = (await msRes.json()) as { id: string };
  const msItemRes = await page.request.post(`${hub.url}/api/items`, {
    data: {
      project_slug: 'smoke',
      title: 'Trim scroll event overhead',
      kind: 'task',
      status: 'ready',
      priority: 'P2',
      milestone_id: linkedMs.id,
    },
  });
  expect(msItemRes.ok()).toBe(true);
  const msLinkRes = await page.request.post(`${hub.url}/api/goals/${created!.id}/links`, {
    data: { target_kind: 'milestone', target_id: linkedMs.id },
  });
  expect(msLinkRes.ok()).toBe(true);

  // Check the Work tab surfaces BOTH directly linked items and tasks inside linked milestones.
  await page.reload();
  await tab(page, 'Work').click();
  await expect(page.getByText('Input Latency Wave').first()).toBeVisible();
  await expect(page.getByText('Optimize brush frame pacing').first()).toBeVisible();
  await expect(page.getByText('Trim scroll event overhead').first()).toBeVisible();

  // Check the Meetings tab displays scheduled meetings and allows adding a new repeatable meeting.
  await tab(page, 'Meetings').click();
  await expect(page.getByText('Crew Strategy Sync').first()).toBeVisible();
  await page.getByRole('button', { name: 'Add Meeting' }).click();
  await expect(page.getByText('New Goal Meeting').first()).toBeVisible();
  await page.getByRole('textbox', { name: 'Meeting title' }).fill('Blocker Standup');
  await page.getByRole('button', { name: 'When queue empties' }).click();
  await page.getByRole('button', { name: 'Create meeting' }).click();
  await expect(page.getByText('Blocker Standup').first()).toBeVisible();

  // Check the Experiments tab renders and logs an experiment.
  await tab(page, 'Experiments').click();
  await page.getByRole('button', { name: 'Log Experiment' }).click();
  await page.getByRole('textbox', { name: 'Experiment title' }).fill('Batch gesture updates');
  await page
    .getByRole('textbox', { name: 'Experiment hypothesis' })
    .fill('Coalescing touch events reduces main-thread jank.');
  await page.getByRole('button', { name: 'Save Experiment' }).click();
  await expect(page.getByText('Batch gesture updates').first()).toBeVisible();

  // Return to Goals list and verify the card shows updated budget and active work.
  await page.getByRole('button', { name: 'All Goals' }).click();
  await expect(visibleText(page, '45 turns/day')).toBeVisible();
  await expect(visibleText(page, '1 in progress')).toBeVisible();
  await expect(visibleText(page, 'Optimize brush frame pacing')).toBeVisible();

  // Re-open the fullscreen goal detail page and jump to its dedicated conversation thread via Goal actions.
  await page.getByRole('button', { name: 'Open goal Polish editor responsiveness' }).click();
  await expect(page).toHaveURL(new RegExp(`/goal/${created!.id}$`));
  await expect(
    page.getByRole('button', { name: 'Open discussion thread for Polish editor responsiveness' }),
  ).toHaveCount(0);
  await page.getByRole('button', { name: 'Goal actions' }).click();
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
      statement: 'Hold smooth frame pacing across desktop and mobile rendering.',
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
