// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  buildDefaultBranchFailureBanner,
  formatDefaultBranchChecksBadge,
  isDefaultBranchChecksFailing,
  MAX_VISIBLE_FAILED_CHECKS,
  normalizeDefaultBranchStatus,
} from '../src/lib/default-branch-checks.ts';

test('formatDefaultBranchChecksBadge maps green, pending, and failing statuses cleanly', () => {
  assert.equal(formatDefaultBranchChecksBadge(null), null);
  assert.equal(formatDefaultBranchChecksBadge(undefined), null);
  assert.equal(
    formatDefaultBranchChecksBadge({ branch: 'main', sha: '0123456789abcdef', status: '   ' }),
    null,
  );

  assert.deepEqual(
    formatDefaultBranchChecksBadge({
      branch: 'main',
      sha: 'abcdef0123456789abcdef0123456789abcdef01',
      status: 'green',
    }),
    {
      branch: 'main',
      statusLabel: 'Green',
      badgeLabel: 'main CI · Green',
      tone: 'success',
      icon: 'check-circle',
      shortSha: 'abcdef01',
      isFailing: false,
    },
  );

  assert.deepEqual(
    formatDefaultBranchChecksBadge({
      branch: 'develop',
      sha: '112233445566',
      status: 'pending',
    }),
    {
      branch: 'develop',
      statusLabel: 'Pending',
      badgeLabel: 'develop CI · Pending',
      tone: 'warning',
      icon: 'clock',
      shortSha: '11223344',
      isFailing: false,
    },
  );

  assert.deepEqual(
    formatDefaultBranchChecksBadge({
      branch: 'main',
      sha: 'deadbeef12345678',
      status: 'failing',
    }),
    {
      branch: 'main',
      statusLabel: 'Failing',
      badgeLabel: 'main CI · Failing',
      tone: 'danger',
      icon: 'alert',
      shortSha: 'deadbeef',
      isFailing: true,
    },
  );

  assert.equal(normalizeDefaultBranchStatus('failed'), 'failing');
  assert.equal(
    formatDefaultBranchChecksBadge({ branch: '', sha: '', status: 'failed' })?.badgeLabel,
    'main CI · Failing',
  );
  assert.equal(
    formatDefaultBranchChecksBadge({ branch: 'release', sha: '', status: 'custom' })?.tone,
    'neutral',
  );
});

test('buildDefaultBranchFailureBanner returns null unless default branch CI is failing', () => {
  assert.equal(buildDefaultBranchFailureBanner(null), null);
  assert.equal(
    buildDefaultBranchFailureBanner({
      branch: 'main',
      sha: 'abcdef0123456789',
      status: 'green',
      failed_checks: [],
    }),
    null,
  );
  assert.equal(
    buildDefaultBranchFailureBanner({
      branch: 'main',
      sha: 'abcdef0123456789',
      status: 'pending',
    }),
    null,
  );
  assert.equal(isDefaultBranchChecksFailing({ branch: 'main', sha: 'abc', status: 'failing' }), true);
});

test('buildDefaultBranchFailureBanner caps visible failed checks at 3 with overflow count and pause notice', () => {
  assert.equal(MAX_VISIBLE_FAILED_CHECKS, 3);

  const banner = buildDefaultBranchFailureBanner({
    branch: 'main',
    sha: '9f8e7d6c5b4a32109f8e7d6c5b4a32109f8e7d6c',
    status: 'failing',
    failed_checks: [
      '  rust-tests  ',
      'clippy',
      'rust-tests',
      '',
      'ui-typecheck',
      'e2e-smoke',
      'cargo-deny',
    ],
    commit_summary: 'fix: tighten merge queue guard',
    checked_at: '2026-12-30T14:30:00Z',
  });

  assert.deepEqual(banner, {
    branch: 'main',
    shortSha: '9f8e7d6c',
    headline: 'main CI failing @ 9f8e7d6c',
    failedChecks: ['rust-tests', 'clippy', 'ui-typecheck'],
    overflowCount: 2,
    failedChecksSummary: 'rust-tests, clippy, ui-typecheck +2 more',
    pauseNotice: 'Auto-merge paused until main is green',
    commitSummary: 'fix: tighten merge queue guard',
    checkedAt: '2026-12-30T14:30:00Z',
  });
});

test('buildDefaultBranchFailureBanner handles exact cap, zero checks, custom branch, and missing sha', () => {
  const exact = buildDefaultBranchFailureBanner({
    branch: 'release',
    sha: '1234567',
    status: 'failing',
    failed_checks: ['build', 'lint', 'test'],
  });
  assert.equal(exact?.headline, 'release CI failing @ 1234567');
  assert.deepEqual(exact?.failedChecks, ['build', 'lint', 'test']);
  assert.equal(exact?.overflowCount, 0);
  assert.equal(exact?.failedChecksSummary, 'build, lint, test');
  assert.equal(exact?.pauseNotice, 'Auto-merge paused until release is green');

  const noChecksNoSha = buildDefaultBranchFailureBanner({
    branch: 'main',
    sha: '',
    status: 'failing',
  });
  assert.equal(noChecksNoSha?.headline, 'main CI failing');
  assert.deepEqual(noChecksNoSha?.failedChecks, []);
  assert.equal(noChecksNoSha?.overflowCount, 0);
  assert.equal(noChecksNoSha?.failedChecksSummary, null);
});

test('Activity and Settings screens wire default-branch CI indicators cleanly', () => {
  const nowScreen = readFileSync(new URL('../src/screens/now-screen.tsx', import.meta.url), 'utf8');
  assert.match(nowScreen, /DefaultBranchCiBanner/);
  assert.match(nowScreen, /bridges\.github\.main_checks/);

  const hubScreen = readFileSync(new URL('../src/screens/hub-screen.tsx', import.meta.url), 'utf8');
  assert.match(hubScreen, /formatDefaultBranchChecksBadge/);
  assert.match(hubScreen, /bridges\.github\.main_checks/);

  const projectDetail = readFileSync(
    new URL('../src/components/settings/project-detail-view.tsx', import.meta.url),
    'utf8',
  );
  assert.match(projectDetail, /formatDefaultBranchChecksBadge/);
  assert.match(projectDetail, /bridges\.github\.main_checks/);
});

test('bridge-store refreshes bridge status on main-ci-red and main-ci-green SSE messages', () => {
  const bridgeStore = readFileSync(
    new URL('../src/state/bridge-store.tsx', import.meta.url),
    'utf8',
  );
  const match = bridgeStore.match(/case 'message_posted':\s*\{([\s\S]*?)case 'message_updated':/);
  assert.ok(match, 'expected message_posted handler in bridge-store.tsx');
  const messagePostedBlock = match[1];
  assert.match(messagePostedBlock, /msg\.external_ref\?\.startsWith\('main-ci-red:'\)/);
  assert.match(messagePostedBlock, /msg\.external_ref\?\.startsWith\('main-ci-green:'\)/);
  assert.match(messagePostedBlock, /refreshReviewSummaries\(activeProjectRef\.current\)/);
});
