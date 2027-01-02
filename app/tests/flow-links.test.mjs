// Run from app/: node --test tests/flow-links.test.mjs  (Node 22.18+ strips TS directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildFlowsTabHref,
  formatFlowDeepLink,
  formatItemDeepLink,
  formatMessageDeepLink,
  formatThreadDeepLink,
  isChannelSlug,
  parseBridgeRefToken,
  parseBridgeUrl,
  parseFlowDeepLinkInputs,
  resolveBridgeFlowHref,
} from '../src/lib/bridge-links.ts';
import {
  buildFlowShortcutUrl,
  consumePendingFlowIntentUrl,
  isNativeFlowIntentsSupported,
  prepareFlowsForAppIntents,
  syncFlowsToAppIntents,
} from '../src/lib/flow-intents.web.ts';

test('parseBridgeUrl handles bare bridge://flows and /flows as flows tab', () => {
  assert.deepEqual(parseBridgeUrl('bridge://flows'), { kind: 'tab', tab: 'flows' });
  assert.deepEqual(parseBridgeUrl('BRIDGE://flows/'), { kind: 'tab', tab: 'flows' });
  assert.deepEqual(parseBridgeUrl('/flows'), { kind: 'tab', tab: 'flows' });
  assert.deepEqual(parseBridgeUrl('/(tabs)/flows'), { kind: 'tab', tab: 'flows' });
  assert.equal(resolveBridgeFlowHref('bridge://flows'), '/(tabs)/flows');
  assert.equal(resolveBridgeFlowHref('/flows'), '/(tabs)/flows');
});

test('parseBridgeUrl handles bridge://flows/<id> with optional query params', () => {
  const simple = parseBridgeUrl('bridge://flows/daily-triage');
  assert.deepEqual(simple, {
    kind: 'flow',
    flowId: 'daily-triage',
    action: 'open',
  });
  assert.equal(resolveBridgeFlowHref(simple), '/(tabs)/flows?flowId=daily-triage');

  const withProject = parseBridgeUrl('bridge://flows/builtin.pr_review?project=bridge&source=shortcut');
  assert.deepEqual(withProject, {
    kind: 'flow',
    flowId: 'builtin.pr_review',
    action: 'open',
    projectSlug: 'bridge',
    source: 'shortcut',
  });
  assert.equal(
    resolveBridgeFlowHref(withProject),
    '/(tabs)/flows?flowId=builtin.pr_review&project=bridge&source=shortcut',
  );

  const relativeOpen = parseBridgeUrl('/flows/deploy_prod?project=bridge-core');
  assert.deepEqual(relativeOpen, {
    kind: 'flow',
    flowId: 'deploy_prod',
    action: 'open',
    projectSlug: 'bridge-core',
  });
});

test('parseBridgeUrl handles bridge://flows/<id>/run with project, dryRun, autoRun, inputs, and source', () => {
  const jsonInputs = JSON.stringify({ branch: 'main', env: 'staging' });
  const url = `bridge://flows/release-gate/run?project=bridge&dryRun=1&autoRun=1&inputs=${encodeURIComponent(jsonInputs)}&source=shortcut`;

  const parsed = parseBridgeUrl(url);
  assert.deepEqual(parsed, {
    kind: 'flow',
    flowId: 'release-gate',
    action: 'run',
    autoRun: true,
    projectSlug: 'bridge',
    dryRun: true,
    inputs: { branch: 'main', env: 'staging' },
    rawInputs: jsonInputs,
    source: 'shortcut',
  });

  const href = resolveBridgeFlowHref(url);
  assert.equal(
    href,
    `/(tabs)/flows?flowId=release-gate&project=bridge&autoRun=1&dryRun=1&inputs=${encodeURIComponent(jsonInputs)}&source=shortcut`,
  );

  // `/run` defaults autoRun to true even when omitted, and respects explicit autoRun=0
  const implicitAutoRun = parseBridgeUrl('bridge://flows/smoke-test/run?project=bridge&dryRun=0');
  assert.deepEqual(implicitAutoRun, {
    kind: 'flow',
    flowId: 'smoke-test',
    action: 'run',
    autoRun: true,
    projectSlug: 'bridge',
    dryRun: false,
  });

  const explicitNoAuto = parseBridgeUrl('bridge://flows/smoke-test/run?autoRun=0&dryRun=1');
  assert.deepEqual(explicitNoAuto, {
    kind: 'flow',
    flowId: 'smoke-test',
    action: 'run',
    autoRun: false,
    dryRun: true,
  });
});

test('parseBridgeUrl handles query-based Expo Router flows links and runId replay deep links', () => {
  const queryFlow = parseBridgeUrl(
    'bridge://flows?flowId=nightly-qa&project=bridge&autoRun=1&dryRun=0&inputs=Run+fast+checks&source=shortcut',
  );
  assert.deepEqual(queryFlow, {
    kind: 'flow',
    flowId: 'nightly-qa',
    action: 'run',
    projectSlug: 'bridge',
    autoRun: true,
    dryRun: false,
    inputs: { note: 'Run fast checks', prompt: 'Run fast checks' },
    rawInputs: 'Run fast checks',
    source: 'shortcut',
  });

  const runViaQuery = parseBridgeUrl('/(tabs)/flows?runId=frun-987654&project=bridge');
  assert.deepEqual(runViaQuery, {
    kind: 'flow',
    runId: 'frun-987654',
    projectSlug: 'bridge',
  });
  assert.equal(
    resolveBridgeFlowHref(runViaQuery),
    '/(tabs)/flows?runId=frun-987654&project=bridge',
  );

  const runViaPath = parseBridgeUrl('bridge://flows/runs/frun-123456?project=bridge');
  assert.deepEqual(runViaPath, {
    kind: 'flow',
    runId: 'frun-123456',
    projectSlug: 'bridge',
  });
  assert.equal(
    buildFlowsTabHref(runViaPath),
    '/(tabs)/flows?runId=frun-123456&project=bridge',
  );
});

test('parseBridgeUrl rejects malformed flow deep links and path traversal', () => {
  assert.equal(parseBridgeUrl('bridge://flows/..'), null);
  assert.equal(parseBridgeUrl('bridge://flows/bad..id/run'), null);
  assert.equal(parseBridgeUrl('bridge://flows/valid-id/unknown-action'), null);
  assert.equal(parseBridgeUrl('bridge://flows/runs'), null);
  assert.equal(parseBridgeUrl('bridge://flows/a/b/c'), null);
  assert.equal(resolveBridgeFlowHref('bridge://item/abcd1234'), null);
});

test('parseFlowDeepLinkInputs supports JSON objects, plain notes, and merging', () => {
  assert.equal(parseFlowDeepLinkInputs(undefined, undefined), undefined);
  assert.equal(parseFlowDeepLinkInputs('   ', ''), undefined);

  assert.deepEqual(parseFlowDeepLinkInputs('{"pr":42,"draft":false}'), {
    pr: 42,
    draft: false,
  });

  assert.deepEqual(parseFlowDeepLinkInputs('Check staging alerts'), {
    note: 'Check staging alerts',
    prompt: 'Check staging alerts',
  });

  // Malformed JSON falls back safely to note/prompt text
  assert.deepEqual(parseFlowDeepLinkInputs('{not-json}'), {
    note: '{not-json}',
    prompt: '{not-json}',
  });

  // Explicit JSON note is preserved while separate note fills missing fields
  assert.deepEqual(parseFlowDeepLinkInputs('{"env":"prod"}', 'Ship tonight'), {
    env: 'prod',
    note: 'Ship tonight',
    prompt: 'Ship tonight',
  });
});

test('buildFlowShortcutUrl generates canonical round-trippable bridge://flows/<id>/run URLs', () => {
  const url = buildFlowShortcutUrl({
    flowId: 'deploy-staging',
    projectSlug: 'bridge',
    dryRun: false,
    autoRun: true,
    inputs: { ref: 'main' },
    source: 'shortcut',
  });
  assert.equal(
    url,
    `bridge://flows/deploy-staging/run?project=bridge&autoRun=1&dryRun=0&inputs=${encodeURIComponent('{"ref":"main"}')}&source=shortcut`,
  );

  const parsed = parseBridgeUrl(url);
  assert.deepEqual(parsed, {
    kind: 'flow',
    flowId: 'deploy-staging',
    action: 'run',
    projectSlug: 'bridge',
    autoRun: true,
    dryRun: false,
    inputs: { ref: 'main' },
    rawInputs: '{"ref":"main"}',
    source: 'shortcut',
  });

  const plainNoteUrl = buildFlowShortcutUrl({
    flowId: 'triage',
    dryRun: true,
    inputs: 'Focus on CI failures',
  });
  assert.equal(
    plainNoteUrl,
    `bridge://flows/triage/run?autoRun=1&dryRun=1&inputs=${encodeURIComponent('Focus on CI failures')}`,
  );
  const parsedNote = parseBridgeUrl(plainNoteUrl);
  assert.equal(parsedNote?.kind, 'flow');
  assert.equal(parsedNote?.dryRun, true);
  assert.deepEqual(parsedNote?.inputs, {
    note: 'Focus on CI failures',
    prompt: 'Focus on CI failures',
  });

  assert.equal(buildFlowShortcutUrl({ flowId: '   ' }), 'bridge://flows');
});

test('prepareFlowsForAppIntents filters disabled/duplicates and prioritizes manual flows first', () => {
  const prepared = prepareFlowsForAppIntents([
    {
      id: 'pr-gate',
      name: 'PR Gate',
      description: 'Checks PRs',
      projectSlug: 'bridge',
      triggerKind: 'github.pr_event',
    },
    {
      id: 'deploy-now',
      name: 'Deploy Now',
      description: 'Manual deploy',
      projectSlug: 'bridge',
      triggerKind: 'core.manual',
    },
    {
      id: 'disabled-flow',
      project_slug: 'bridge',
      name: 'Disabled Flow',
      description: 'Should be skipped',
      source: 'user',
      enabled: false,
      trigger_kind: 'core.manual',
      spec: {
        id: 'disabled-flow',
        name: 'Disabled Flow',
        description: '',
        enabled: false,
        source: 'user',
        trigger: { use: 'core.manual', with: {} },
        steps: [],
      },
    },
    {
      id: 'deploy-now',
      name: 'Duplicate Deploy',
      projectSlug: 'bridge',
      triggerKind: 'core.manual',
    },
    {
      id: '  ',
      name: 'Missing ID',
    },
  ]);

  assert.deepEqual(prepared, [
    {
      id: 'deploy-now',
      name: 'Deploy Now',
      description: 'Manual deploy',
      projectSlug: 'bridge',
      triggerKind: 'core.manual',
    },
    {
      id: 'pr-gate',
      name: 'PR Gate',
      description: 'Checks PRs',
      projectSlug: 'bridge',
      triggerKind: 'github.pr_event',
    },
  ]);
});

test('web flow-intents shim is a clean no-op', async () => {
  assert.equal(isNativeFlowIntentsSupported(), false);
  assert.equal(await syncFlowsToAppIntents([{ id: 'f1', name: 'Test' }]), 0);
  assert.equal(consumePendingFlowIntentUrl(), null);
});

test('existing bridge-links behavior remains 100% intact', () => {
  assert.deepEqual(parseBridgeUrl('bridge://item/abcd1234'), { kind: 'item', id: 'abcd1234' });
  assert.deepEqual(parseBridgeUrl('bridge://thread/abcd1234?seq=42'), {
    kind: 'thread',
    id: 'abcd1234',
    seq: 42,
  });
  assert.deepEqual(parseBridgeUrl('bridge://pr/128'), { kind: 'pr', prNumber: 128 });
  assert.deepEqual(parseBridgeUrl('bridge://message/99'), { kind: 'message', seq: 99 });
  assert.deepEqual(parseBridgeUrl('bridge://chat?channel=general&seq=7'), {
    kind: 'channel',
    channel: 'general',
    seq: 7,
  });
  assert.deepEqual(parseBridgeUrl('bridge://now'), { kind: 'tab', tab: 'now' });
  assert.deepEqual(parseBridgeRefToken('item:abcd1234'), { kind: 'item', id: 'abcd1234' });
  assert.deepEqual(parseBridgeRefToken('thread:abcd1234#12'), {
    kind: 'thread',
    id: 'abcd1234',
    seq: 12,
  });
  assert.equal(isChannelSlug('general'), true);
  assert.equal(isChannelSlug('deadbeef'), false);
  assert.equal(formatMessageDeepLink({ seq: 5, channel: '#general' }), '[#5 in #general](bridge://channel/general?seq=5)');
  assert.equal(formatItemDeepLink({ id: 'abcd1234', pr_number: 12, title: 'Fix' }), '[PR #12 — Fix](bridge://item/abcd1234)');
  assert.equal(formatThreadDeepLink({ id: 'abcd1234', title: 'Debug' }), '[Debug](bridge://thread/abcd1234)');
  assert.equal(
    formatFlowDeepLink({ id: 'daily-triage', name: 'Daily Triage', projectSlug: 'bridge', run: true, dryRun: false }),
    '[Daily Triage](bridge://flows/daily-triage/run?project=bridge&autoRun=1&dryRun=0)',
  );
});
