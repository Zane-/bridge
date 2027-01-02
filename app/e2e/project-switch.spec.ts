import { expect, type Page } from '@playwright/test';

import { signIn, test } from './fixtures';

const tab = (page: Page, name: string) =>
  page.getByRole('tab', { name: new RegExp(`^${name}\\b`) }).first();

const switcherButton = (page: Page) =>
  page.getByRole('button', { name: /^Switch project\b/ }).first();

async function ensureSecondProject(page: Page, hubUrl: string) {
  const existing = await page.request.get(`${hubUrl}/api/projects`);
  expect(existing.ok()).toBe(true);
  const projects = (await existing.json()) as { slug: string }[];
  // Use a slug that sorts after "smoke" so other worker-shared tests keep "smoke" as default.
  if (projects.some((p) => p.slug === 'zeta')) {
    return;
  }

  const post = async (route: string, data: unknown) => {
    const res = await page.request.post(`${hubUrl}${route}`, { data });
    expect(res.ok(), `${route} returned ${res.status()}`).toBe(true);
    return res.json();
  };

  await post('/api/projects', { slug: 'zeta', name: 'Zeta Project' });
  await post('/api/items', {
    project_slug: 'zeta',
    title: 'Zeta isolated task',
    kind: 'task',
    status: 'ready',
    description: 'Only belongs to zeta.',
  });
  await post('/api/items', {
    project_slug: 'zeta',
    title: 'Zeta isolated pull request',
    kind: 'pr',
    status: 'in_review',
    pr_number: 42,
    pr_url: 'https://github.com/acme/zeta/pull/42',
    branch: 'zeta/isolated',
  });
  await post('/api/messages', {
    project_slug: 'zeta',
    channel: 'general',
    body: 'Hello from Zeta Project chat',
  });
}

test('switches projects cleanly, scopes every tab, and persists across reload', async ({
  page,
  hub,
}) => {
  await signIn(page, hub);
  await ensureSecondProject(page, hub.url);

  await page.goto(hub.url);
  await expect(switcherButton(page)).toContainText('Smoke Project');

  // Switch from Smoke Project -> Zeta Project.
  await switcherButton(page).click();
  await expect(page.getByText('Switch Project', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Zeta Project' }).click();

  await expect(switcherButton(page)).toContainText('Zeta Project');

  // Work tab should show Zeta's task and none of Smoke's.
  await tab(page, 'Work').click();
  await expect(page.getByText('Zeta isolated task').filter({ visible: true }).first()).toBeVisible();
  await expect(page.getByText(hub.itemTitle)).toHaveCount(0);

  // Reviews tab should show Zeta's PR and none of Smoke's.
  await tab(page, 'Reviews').click();
  await expect(
    page.getByText('Zeta isolated pull request').filter({ visible: true }).first(),
  ).toBeVisible();
  await expect(page.getByText(hub.prTitle)).toHaveCount(0);

  // Chat tab should show Zeta's message.
  await tab(page, 'Chat').click();
  await expect(
    page.getByText('Hello from Zeta Project chat').filter({ visible: true }).first(),
  ).toBeVisible();

  // Reload persists Zeta Project as active.
  await page.reload();
  await expect(switcherButton(page)).toContainText('Zeta Project');

  // Switch back to Smoke Project and verify Smoke's task returns.
  await switcherButton(page).click();
  await page.getByRole('button', { name: 'Smoke Project' }).click();
  await expect(switcherButton(page)).toContainText('Smoke Project');

  await tab(page, 'Work').click();
  await expect(page.getByText(hub.itemTitle).filter({ visible: true }).first()).toBeVisible();
  await expect(page.getByText('Zeta isolated task')).toHaveCount(0);
});

test('late bootstrap response from a superseded project switch never snaps back', async ({
  page,
  hub,
}) => {
  await signIn(page, hub);
  await ensureSecondProject(page, hub.url);

  await page.goto(hub.url);
  await expect(switcherButton(page)).toContainText('Smoke Project');

  let markZetaStarted!: () => void;
  const zetaStarted = new Promise<void>((resolve) => {
    markZetaStarted = resolve;
  });
  let releaseZetaResponse!: () => void;
  const zetaRelease = new Promise<void>((resolve) => {
    releaseZetaResponse = resolve;
  });
  let interceptedZeta = false;

  await page.route('**/api/bootstrap**', async (route) => {
    const url = new URL(route.request().url());
    if (!interceptedZeta && url.searchParams.get('project') === 'zeta') {
      interceptedZeta = true;
      const response = await route.fetch();
      markZetaStarted();
      await zetaRelease;
      await route.fulfill({ response });
      return;
    }
    await route.fallback();
  });

  // Start switching to Zeta Project, holding its /api/bootstrap?project=zeta response in flight.
  await switcherButton(page).click();
  await page.getByRole('button', { name: 'Zeta Project' }).click();
  await zetaStarted;

  // Immediately switch back to Smoke Project while Zeta's bootstrap is still pending.
  await switcherButton(page).click();
  await page.getByRole('button', { name: 'Smoke Project' }).click();
  await expect(switcherButton(page)).toContainText('Smoke Project');

  // Now release the stale Zeta bootstrap response and verify the app stays on Smoke Project.
  releaseZetaResponse();
  await page.waitForTimeout(400);

  await expect(switcherButton(page)).toContainText('Smoke Project');
  await tab(page, 'Work').click();
  await expect(page.getByText(hub.itemTitle).filter({ visible: true }).first()).toBeVisible();
  await expect(page.getByText('Zeta isolated task')).toHaveCount(0);
});
