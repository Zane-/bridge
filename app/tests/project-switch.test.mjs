// Run from app/: node --test tests/*.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  getNotificationResponseKey,
  NotificationTapDeduper,
  ProjectSwitchTracker,
  resolveGoalProjectSync,
} from '../src/lib/project-switch.ts';

test('ProjectSwitchTracker rejects stale bootstrap from old project after project switch', () => {
  const tracker = new ProjectSwitchTracker();

  const initialBoot = tracker.beginBootstrap('alpha');
  assert.equal(tracker.commitBootstrap(initialBoot, 'alpha'), true);
  assert.equal(tracker.getCurrentProject(), 'alpha');

  // Background refresh starts for alpha, then user switches to beta before it finishes.
  const staleAlphaRefresh = tracker.beginBootstrap('alpha', { tracksLoading: true });
  const switchToBeta = tracker.beginProjectSwitch('beta');
  assert.equal(tracker.isSwitchCurrent(switchToBeta), true);
  assert.equal(tracker.isLatestLoadingBootstrap(staleAlphaRefresh), false);

  const betaBootstrap = tracker.beginBootstrap('beta', { tracksLoading: true });
  assert.equal(tracker.isLatestLoadingBootstrap(betaBootstrap), true);

  // Stale alpha response resolves late and must be discarded so it cannot revert to alpha.
  assert.equal(tracker.commitBootstrap(staleAlphaRefresh, 'alpha'), false);
  assert.equal(tracker.getCurrentProject(), 'beta');

  // Beta bootstrap succeeds and commits.
  assert.equal(tracker.commitBootstrap(betaBootstrap, 'beta'), true);
  assert.equal(tracker.getCurrentProject(), 'beta');
});

test('ProjectSwitchTracker handles rapid A -> B -> C switches without reviving superseded switches', () => {
  const tracker = new ProjectSwitchTracker();

  const swB = tracker.beginProjectSwitch('beta');
  const swC = tracker.beginProjectSwitch('gamma');

  assert.equal(tracker.isSwitchCurrent(swB), false);
  assert.equal(tracker.isSwitchCurrent(swC), true);

  const gammaReq = tracker.beginBootstrap('gamma', { tracksLoading: true });
  assert.equal(tracker.commitBootstrap(gammaReq, 'gamma'), true);
  assert.equal(tracker.getCurrentProject(), 'gamma');
});

test('ProjectSwitchTracker discards out-of-order bootstraps within the same project epoch', () => {
  const tracker = new ProjectSwitchTracker();
  tracker.beginProjectSwitch('alpha');

  const older = tracker.beginBootstrap('alpha', { tracksLoading: true });
  const newer = tracker.beginBootstrap('alpha', { tracksLoading: true });

  assert.equal(tracker.isLatestLoadingBootstrap(older), false);
  assert.equal(tracker.isLatestLoadingBootstrap(newer), true);

  // Newer response finishes first; older response arriving later must not clobber it.
  assert.equal(tracker.commitBootstrap(newer, 'alpha'), true);
  assert.equal(tracker.commitBootstrap(older, 'alpha'), false);
});

test('silent background bootstraps never prevent refreshAll from clearing loading', () => {
  const tracker = new ProjectSwitchTracker();
  tracker.beginProjectSwitch('alpha');

  const userRefresh = tracker.beginBootstrap('alpha', { tracksLoading: true });
  // Background incremental poll / approval reconcile starts while refreshAll is still in flight.
  const backgroundPoll = tracker.beginBootstrap('alpha');

  assert.equal(tracker.isLatestLoadingBootstrap(backgroundPoll), false);
  assert.equal(tracker.isLatestLoadingBootstrap(userRefresh), true);

  // Even after backgroundPoll commits, refreshAll still owns and clears loading on completion.
  assert.equal(tracker.commitBootstrap(backgroundPoll, 'alpha'), true);
  assert.equal(tracker.isLatestLoadingBootstrap(userRefresh), true);
  assert.equal(tracker.commitBootstrap(userRefresh, 'alpha'), false);

  // A session reset or project switch DOES revoke loading ownership from userRefresh.
  tracker.resetSession();
  assert.equal(tracker.isLatestLoadingBootstrap(userRefresh), false);
});

test('ProjectSwitchTracker invalidates scoped requests across A -> B -> A switches and session resets', () => {
  const tracker = new ProjectSwitchTracker();
  tracker.beginProjectSwitch('alpha');

  const alphaRunsReq = tracker.beginScopedRequest('alpha');
  assert.equal(tracker.isScopedRequestCurrent(alphaRunsReq), true);

  // Switch to beta and back to alpha: epoch advanced, so the pre-switch alpha request is stale.
  tracker.beginProjectSwitch('beta');
  assert.equal(tracker.isScopedRequestCurrent(alphaRunsReq), false);

  tracker.beginProjectSwitch('alpha');
  assert.equal(tracker.isScopedRequestCurrent(alphaRunsReq), false);

  const freshAlphaReq = tracker.beginScopedRequest('alpha');
  assert.equal(tracker.isScopedRequestCurrent(freshAlphaReq), true);

  // Sign-out resets the session and invalidates all in-flight requests.
  tracker.resetSession();
  assert.equal(tracker.isScopedRequestCurrent(freshAlphaReq), false);
});

test('ProjectSwitchTracker accepts server fallback slug when switching to a removed project', () => {
  const tracker = new ProjectSwitchTracker();
  tracker.beginProjectSwitch('removed-slug');
  const req = tracker.beginBootstrap('removed-slug', { tracksLoading: true });

  assert.equal(tracker.commitBootstrap(req, 'default-project'), true);
  assert.equal(tracker.getCurrentProject(), 'default-project');
});

test('NotificationTapDeduper processes each notification response once and ignores replays', () => {
  const deduper = new NotificationTapDeduper();
  const response = {
    actionIdentifier: 'expo.modules.notifications.actions.DEFAULT',
    notification: {
      date: 1735800000,
      request: {
        identifier: 'notif-123',
        content: {
          data: { bridge: { project_slug: 'alpha', channel: 'general' } },
        },
      },
    },
  };

  assert.equal(
    getNotificationResponseKey(response),
    'notif-123:expo.modules.notifications.actions.DEFAULT',
  );
  // First claim succeeds (e.g. cold launch getLastNotificationResponseAsync).
  assert.equal(deduper.claim(response), true);
  // Replay on subsequent project switch or duplicate listener delivery is rejected.
  assert.equal(deduper.claim(response), false);

  // A new notification with a new identifier is processed normally.
  const nextResponse = {
    ...response,
    notification: {
      ...response.notification,
      request: {
        ...response.notification.request,
        identifier: 'notif-456',
      },
    },
  };
  assert.equal(deduper.claim(nextResponse), true);
  assert.equal(deduper.claim(nextResponse), false);

  // Null / dataless responses are ignored cleanly.
  assert.equal(deduper.claim(null), false);
  assert.equal(deduper.claim({ notification: { request: { identifier: 'empty', content: {} } } }), false);
});

test('NotificationTapDeduper handles anonymous responses without a request identifier', () => {
  const deduper = new NotificationTapDeduper();
  const anon = {
    notification: {
      date: 42,
      request: {
        content: { data: { bridge: { project_slug: 'beta' } } },
      },
    },
  };

  assert.equal(deduper.claim(anon), true);
  assert.equal(deduper.claim(anon), false);
});

test('resolveGoalProjectSync waits for active project init, aligns once per goal, and never snaps back', () => {
  // Before active project initializes, do not latch synced key prematurely.
  const beforeInit = resolveGoalProjectSync({
    lastSyncedKey: null,
    goalId: 'goal-1',
    goalProjectSlug: 'beta',
    currentProjectSlug: '',
  });
  assert.deepEqual(beforeInit, {
    nextSyncedKey: null,
    targetProjectSlug: null,
  });

  // Initial load of a beta goal while active project is alpha -> aligns once to beta.
  const first = resolveGoalProjectSync({
    lastSyncedKey: beforeInit.nextSyncedKey,
    goalId: 'goal-1',
    goalProjectSlug: 'beta',
    currentProjectSlug: 'alpha',
  });
  assert.deepEqual(first, {
    nextSyncedKey: 'goal-1:beta',
    targetProjectSlug: 'beta',
  });

  // User later switches manually to alpha while goal-1 is still mounted -> must NOT snap back.
  const afterManualSwitch = resolveGoalProjectSync({
    lastSyncedKey: first.nextSyncedKey,
    goalId: 'goal-1',
    goalProjectSlug: 'beta',
    currentProjectSlug: 'alpha',
  });
  assert.deepEqual(afterManualSwitch, {
    nextSyncedKey: 'goal-1:beta',
    targetProjectSlug: null,
  });

  // Opening a different goal in gamma aligns to gamma once.
  const secondGoal = resolveGoalProjectSync({
    lastSyncedKey: afterManualSwitch.nextSyncedKey,
    goalId: 'goal-2',
    goalProjectSlug: 'gamma',
    currentProjectSlug: 'alpha',
  });
  assert.deepEqual(secondGoal, {
    nextSyncedKey: 'goal-2:gamma',
    targetProjectSlug: 'gamma',
  });
});
