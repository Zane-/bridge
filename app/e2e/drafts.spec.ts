import { expect, type Page } from '@playwright/test';

import { composer, signIn, test } from './fixtures';
import type { Hub } from './hub';

async function openChat(page: Page, hub: Hub) {
  await signIn(page, hub);
  await page.goto(`${hub.url}/chat`);
  await expect(composer(page)).toBeVisible();
}

async function openChannel(page: Page, name: string) {
  await page.getByText(`#${name}`, { exact: true }).first().click();
  await expect(page.getByLabel(new RegExp(`^Message #${name} `))).toBeVisible();
}

async function type(page: Page, text: string) {
  await composer(page).click();
  await page.keyboard.type(text);
}

/** Pastes a tiny image into whatever has focus. */
async function pasteImage(page: Page) {
  await page.evaluate(() => {
    const data = new DataTransfer();
    data.items.add(new File([new Uint8Array([137, 80, 78, 71])], 'shot.png', { type: 'image/png' }));
    (document.activeElement ?? document.body).dispatchEvent(
      new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }),
    );
  });
}

const attachment = (page: Page) => page.getByRole('button', { name: 'Remove shot.png' });

test('a draft stays in its channel and survives a reload', async ({ page, hub }) => {
  await openChat(page, hub);
  await type(page, 'only for general');
  await pasteImage(page);
  await expect(attachment(page)).toBeVisible();

  await openChannel(page, 'reviews');
  await expect(composer(page)).toHaveText('');
  await expect(attachment(page)).toHaveCount(0);
  await type(page, 'only for reviews');

  await openChannel(page, 'general');
  await expect(composer(page)).toHaveText('only for general');
  await expect(attachment(page)).toBeVisible();

  await page.reload();
  await expect(composer(page)).toHaveText('only for general');
  await expect(attachment(page)).toBeVisible();
  await openChannel(page, 'reviews');
  await expect(composer(page)).toHaveText('only for reviews');
});

test('a pasted image goes only to the focused composer', async ({ page, hub }) => {
  await openChat(page, hub);
  await composer(page).focus();
  await pasteImage(page);
  await expect(attachment(page)).toHaveCount(1);
  await composer(page).blur();
  await pasteImage(page);
  // The upload would start within the same event; give a wrong one time to show.
  await page.waitForTimeout(500);
  await expect(attachment(page)).toHaveCount(1);
});

test('Return sends on desktop and starts a new line on a phone', async ({ page, hub }, info) => {
  await openChat(page, hub);
  const text = `return key ${info.project.name}`;
  await type(page, text);
  await page.keyboard.press('Enter');
  if (info.project.name === 'phone') {
    await page.keyboard.type('second line');
    expect(await composer(page).innerText()).toMatch(new RegExp(`^${text}\\nsecond line\\s*$`));
  } else {
    await expect(composer(page)).toHaveText('');
    await expect(page.getByText(text).first()).toBeVisible();
  }
});

test('Return during a composition never sends', async ({ page, hub }, info) => {
  await openChat(page, hub);
  const cdp = await page.context().newCDPSession(page);
  const compose = (text: string) =>
    cdp.send('Input.imeSetComposition', {
      text,
      selectionStart: text.length,
      selectionEnd: text.length,
    });
  let posts = 0;
  page.on('request', (req) => {
    if (req.method() === 'POST' && req.url().endsWith('/api/messages')) posts += 1;
  });

  await type(page, '@');
  await compose('al');
  await page.keyboard.press('Enter');
  if (info.project.name === 'phone') {
    // Phone keyboards keep the word composing, so this Return is meant for the mention list.
    await expect(composer(page)).toHaveText(/^@all\s*$/);
    // The composer refocuses itself on the next frame, which would move the caret mid-word.
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => setTimeout(done, 50))));
    await compose('word');
    await page.keyboard.press('Enter');
    const draft = () => composer(page).innerText();
    await expect.poll(draft).toMatch(/^@all\sword\n/);
    await page.keyboard.type('next');
    await expect.poll(draft).toMatch(/^@all\sword\nnext\s*$/);
  }
  await page.waitForTimeout(300);
  expect(posts).toBe(0);
});

test('Reply leaves the caret after the mention', async ({ page, hub }) => {
  await signIn(page, hub);
  const body = `please reply ${Date.now()}`;
  const sent = await page.request.post(`${hub.url}/api/messages`, {
    data: { project_slug: 'smoke', channel: 'general', body, mirror_to_discord: false },
    headers: { origin: hub.url },
  });
  expect(sent.ok(), `post returned ${sent.status()}`).toBe(true);
  // Reply is offered on other people's messages only, and the hub has one account.
  await page.route('**/api/bootstrap*', async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    for (const m of json.messages) if (m.body === body) m.author_id = 'colleague';
    await route.fulfill({ response, json });
  });
  await page.goto(`${hub.url}/chat`);
  await page.getByRole('button', { name: 'Reply to message' }).last().click();
  await expect(composer(page)).toBeFocused();
  await page.keyboard.type('thanks');
  await expect(composer(page)).toHaveText(/^@colleague\sthanks$/);
});

test('signing out removes saved drafts', async ({ page, hub }) => {
  await openChat(page, hub);
  await type(page, 'private thought');
  const saved = () =>
    page.evaluate(() => Object.keys(localStorage).filter((k) => k.startsWith('bridge.draft.')));
  expect(await saved()).toHaveLength(1);
  await page.goto(`${hub.url}/hub`);
  await page.getByText('Session & Server').filter({ visible: true }).first().click();
  await page.getByRole('button', { name: 'Sign Out' }).click();
  await expect(page.getByPlaceholder('brg_...')).toBeVisible();
  expect(await saved()).toEqual([]);
});

test('a draft sent in one tab is gone from the other', async ({ page, hub, context }) => {
  await openChat(page, hub);
  await type(page, 'send me once');
  // The second tab reads the hub's own web build, so stand in for it with the same storage event.
  const other = await context.newPage();
  await other.route('**/*', (route) => route.fulfill({ contentType: 'text/html', body: '<p>' }));
  await other.goto(hub.url);
  await other.evaluate(() => {
    for (const key of Object.keys(localStorage)) {
      if (key.startsWith('bridge.draft.')) localStorage.removeItem(key);
    }
  });
  await expect(composer(page)).toHaveText('');
});
