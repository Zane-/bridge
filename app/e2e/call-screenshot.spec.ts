import { expect, type Page } from '@playwright/test';

import { signIn, test as base } from './fixtures';
import { type Hub, startHub } from './hub';

const test = base.extend<object, { hub: Hub }>({
  hub: [
    async ({}, use) => {
      const hub = await startHub({ voice: true });
      await use(hub);
      await hub.stop();
    },
    { scope: 'worker' },
  ],
});

/** A 1x1 PNG, so the thumbnail the app draws is a real image. */
const PNG =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

/** Starts a call in the seeded project, joins it and opens it. */
async function openCall(page: Page, hub: Hub): Promise<string> {
  await signIn(page, hub);
  const headers = { authorization: `Bearer ${hub.token}` };
  const started = await page.request.post(`${hub.url}/api/projects/smoke/calls`, {
    headers,
    data: {},
  });
  expect(started.status(), await started.text()).toBe(201);
  const { id } = (await started.json()) as { id: string };
  const joined = await page.request.post(`${hub.url}/api/calls/${id}/join`, { headers, data: {} });
  expect(joined.ok(), await joined.text()).toBe(true);
  await page.goto(`${hub.url}/call/${id}`);
  // The paste listener goes on with the button it sits beside.
  await expect(page.getByRole('button', { name: 'Share screenshot' })).toBeVisible();
  return id;
}

async function paste(page: Page, name: string, type: string, base64: string) {
  await page.evaluate(
    ([fileName, fileType, data]) => {
      const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
      const transfer = new DataTransfer();
      transfer.items.add(new File([bytes], fileName, { type: fileType }));
      document.body.dispatchEvent(
        new ClipboardEvent('paste', { clipboardData: transfer, bubbles: true, cancelable: true }),
      );
    },
    [name, type, base64] as const,
  );
}

test('a screenshot pasted into a call reaches the transcript and the task it is attached to', async ({
  page,
  hub,
}) => {
  const uploads: string[] = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/api/attachments') {
      uploads.push(request.url());
    }
  });
  const callId = await openCall(page, hub);
  const headers = { authorization: `Bearer ${hub.token}` };

  await paste(page, 'drawing.svg', 'image/svg+xml', 'PHN2Zy8+');
  await expect(page.getByText('Share a PNG, JPEG, GIF or WebP screenshot').first()).toBeVisible();
  expect(uploads, 'a refused image is not uploaded').toEqual([]);

  await paste(page, 'shot.png', 'image/png', PNG);
  await expect(page.getByText('Screenshot shared with the call').first()).toBeVisible();
  expect(uploads).toHaveLength(1);
  const transcript = await page.request.get(`${hub.url}/api/calls/${callId}/transcript`, {
    headers,
  });
  const lines = (await transcript.json()) as { attachment_id?: string; text: string }[];
  expect(lines).toHaveLength(1);
  const shot = lines[0].attachment_id;
  expect(shot).toBeTruthy();

  await page.getByRole('tab', { name: /Proposals/ }).click();
  await page.getByRole('button', { name: '+ New proposal' }).click();
  await page.getByPlaceholder('Short actionable title…').fill('Button overlaps the title');
  await page.getByRole('checkbox', { name: 'Attach screenshot 1' }).click();
  await page.getByRole('button', { name: 'Add proposal (v1)' }).click();
  await page.getByRole('button', { name: 'Approve → Backlog' }).click();
  await expect(page.getByRole('button', { name: /^Open backlog item/ })).toBeVisible();

  const filed = await page.request.get(`${hub.url}/api/items?project_slug=smoke`, { headers });
  const body = (await filed.json()) as
    | { title: string; description: string }[]
    | { items: { title: string; description: string }[] };
  const item = (Array.isArray(body) ? body : body.items).find(
    (i) => i.title === 'Button overlaps the title',
  );
  expect(item?.description).toContain(`/api/attachments/${shot}`);
});
