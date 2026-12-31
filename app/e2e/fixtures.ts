/// <reference types="node" />

import { existsSync } from 'node:fs';
import path from 'node:path';

import { expect, type Page, test as base } from '@playwright/test';

import { type Hub, startHub } from './hub';

const WEB_DIR =
  process.env.BRIDGE_E2E_WEB_DIR || path.join(__dirname, '../node_modules/.cache/bridge-e2e/web');
const HUB_ROUTE = /^\/(api|mcp|health)(\/|$)/;

export const test = base.extend<{ crashes: string[] }, { hub: Hub }>({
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
   * The hub may embed only a placeholder page or an older app/dist, so testing that copy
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

export async function signIn(page: Page, hub: Hub) {
  const res = await page.request.post(`${hub.url}/api/auth/session`, {
    data: { token: hub.token },
  });
  expect(res.ok(), `sign-in returned ${res.status()}`).toBe(true);
}

/** The channel composer: a contenteditable on web, labelled with its placeholder. */
export const composer = (page: Page) => page.getByLabel(/^Message #/);
