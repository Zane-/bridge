/// <reference types="node" />

import path from 'node:path';

import { defineConfig, devices } from '@playwright/test';

/**
 * Browser smoke test: the web app built from this checkout, against a real hub on a
 * temporary database. Run it with:
 *
 *   cargo build -p bridge-server          # once, and after Rust changes
 *   npx playwright install chromium       # once
 *   npm run test:e2e                      # builds the web app, then runs the tests
 *
 * BRIDGE_E2E_HUB_BIN overrides the hub binary (default: target/debug/bridge).
 * BRIDGE_E2E_WEB_DIR tests a web build made elsewhere, when node_modules must not be written to:
 * export to that directory, then run `playwright test` with `--output` pointing outside it too.
 */
const cacheDir = path.join(__dirname, '../node_modules/.cache/bridge-e2e');

export default defineConfig({
  testDir: __dirname,
  outputDir: path.join(cacheDir, 'results'),
  forbidOnly: Boolean(process.env.CI),
  // No retries: a smoke test that only passes the second time is reporting something.
  retries: 0,
  fullyParallel: true,
  timeout: 30_000,
  expect: { timeout: 10_000 },
  // In CI, `github` also reports each failure as a check annotation, so the failing test and
  // assertion can be read without the job log.
  reporter: process.env.CI ? [['list'], ['github']] : 'list',
  use: { screenshot: 'only-on-failure', trace: 'retain-on-failure' },
  projects: [
    {
      name: 'desktop',
      use: { ...devices['Desktop Chrome'], viewport: { width: 1280, height: 800 } },
    },
    { name: 'phone', use: { ...devices['Pixel 7'] } },
  ],
});
