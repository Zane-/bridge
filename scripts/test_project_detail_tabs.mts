import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  DEFAULT_PROJECT_DETAIL_TAB,
  PROJECT_DETAIL_TABS,
  resolveDetailTabForProject,
  resolveProjectDetailTabDots,
} from '../app/src/lib/project-detail-tabs.ts';

test('Project Settings defines 4 intuitive categories anchored on Permissions and Automations', () => {
  assert.equal(DEFAULT_PROJECT_DETAIL_TAB, 'general');
  assert.deepEqual(
    PROJECT_DETAIL_TABS.map((t) => [t.key, t.label]),
    [
      ['general', 'General'],
      ['permissions', 'Permissions'],
      ['automations', 'Automations'],
      ['build', 'Build'],
    ],
  );
});

test('resolveProjectDetailTabDots surfaces unsaved edits, auto-merge, memory review, and verify suites', () => {
  assert.deepEqual(
    resolveProjectDetailTabDots({
      metaDirty: false,
      effectiveAutoMerge: false,
      activeAutopilotsCount: 0,
      memoryNeedsReviewCount: 0,
      verifySuitesCount: 0,
    }),
    { general: null, permissions: null, automations: null, build: null },
  );

  assert.deepEqual(
    resolveProjectDetailTabDots({
      metaDirty: true,
      effectiveAutoMerge: true,
      activeAutopilotsCount: 4,
      memoryNeedsReviewCount: 0,
      verifySuitesCount: 2,
    }),
    { general: 'accent', permissions: 'warning', automations: 'accent', build: 'success' },
  );

  // Pending memory reviews take visual priority over active autopilot count on Automations.
  const reviewPriority = resolveProjectDetailTabDots({
    metaDirty: false,
    effectiveAutoMerge: false,
    activeAutopilotsCount: 5,
    memoryNeedsReviewCount: 2,
    verifySuitesCount: 0,
  });
  assert.equal(reviewPriority.automations, 'warning');
});

test('resolveDetailTabForProject preserves active tab for the same project and resets on project switch', () => {
  assert.equal(resolveDetailTabForProject('alpha', 'alpha', 'automations'), 'automations');
  assert.equal(resolveDetailTabForProject('Alpha', 'alpha', 'permissions'), 'permissions');
  assert.equal(resolveDetailTabForProject('alpha', 'beta', 'automations'), 'general');
  assert.equal(resolveDetailTabForProject(null, 'alpha', 'build'), 'general');
});

test('ProjectDetailView renders a 4-tab segmented switcher wiring all category panels', () => {
  const src = readFileSync(
    new URL('../app/src/components/settings/project-detail-view.tsx', import.meta.url),
    'utf8',
  );
  assert.match(src, /accessibilityRole="tablist"/);
  assert.match(src, /PROJECT_DETAIL_TABS\.map/);
  assert.match(src, /<ProjectGeneralTab/);
  assert.match(src, /<ProjectPermissionsTab/);
  assert.match(src, /<ProjectBuildTab/);
  assert.match(src, /activeTab === 'automations'/);
});
