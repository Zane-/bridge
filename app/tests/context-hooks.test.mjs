// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  adaptLegacyRunMemoriesToTraces,
  canManageProjectHooks,
  createHookOverridesDraft,
  effectiveCharBudget,
  effectivePriority,
  effectiveTimeoutMs,
  formatEffectiveHookSettings,
  formatHookDurationMs,
  formatHookPhaseMeta,
  formatHookStatusMeta,
  formatInjectedChars,
  formatTraceItemKindMeta,
  formatTraceScore,
  hasHookOverrides,
  HOOK_PHASES,
  HOOK_RUN_STATUSES,
  isAbortError,
  isHookWarningStatus,
  isLegacyAdaptedTrace,
  isUnsupportedContextHooksError,
  normalizeProjectHookDescriptor,
  normalizeProjectHooksSettingsResponse,
  normalizeRunContextTraceResponse,
  summarizeRunContextTraces,
  validateHookOverridesDraft,
} from '../src/lib/context-hooks.ts';

function makeTrace(overrides = {}) {
  return {
    id: 'trace-1',
    project_slug: 'alpha',
    run_id: 'run-42',
    hook_id: 'memory.recall',
    phase: 'pre_turn',
    status: 'ok',
    duration_ms: 4,
    cache_hit: true,
    chars_injected: 842,
    items: [
      {
        item_id: 'mem-1',
        title: 'Isolate release builds',
        kind: 'pinned',
        score: null,
        reason: 'pinned',
      },
    ],
    note: null,
    created_at: '2026-12-30T10:00:00Z',
    ...overrides,
  };
}

function makeHookDescriptor(overrides = {}) {
  const baseSetting = {
    project_slug: 'alpha',
    hook_id: 'memory.recall',
    enabled: true,
    priority_override: null,
    timeout_ms_override: null,
    char_budget_override: null,
    updated_at: '2026-12-30T10:00:00Z',
  };
  return {
    hook_id: 'memory.recall',
    display_name: 'Project Memory Recall',
    description: 'Injects pinned and hybrid-recalled project memories before turn start.',
    phases: ['pre_turn', 'session_event'],
    default_priority: 100,
    default_timeout_ms: 2500,
    default_char_budget: 8000,
    ...overrides,
    setting: {
      ...baseSetting,
      ...(overrides.setting ?? {}),
    },
  };
}

test('summarizeRunContextTraces aggregates duration, items, chars, cache hits, warnings, and phase groups', () => {
  assert.deepEqual(HOOK_PHASES, ['pre_turn', 'post_turn', 'session_event']);
  assert.deepEqual(HOOK_RUN_STATUSES, ['ok', 'skipped', 'timed_out', 'error', 'disabled']);

  const empty = summarizeRunContextTraces([]);
  assert.equal(empty.hookCount, 0);
  assert.equal(empty.totalDurationMs, 0);
  assert.equal(empty.totalItemsInjected, 0);
  assert.equal(empty.totalCharsInjected, 0);
  assert.equal(empty.cacheHitCount, 0);
  assert.equal(empty.warningCount, 0);
  assert.equal(empty.hasWarnings, false);
  assert.deepEqual(empty.phasesPresent, []);

  const traces = [
    makeTrace({
      id: 't-post',
      hook_id: 'checkpoint.capture',
      phase: 'post_turn',
      status: 'skipped',
      duration_ms: 2,
      cache_hit: false,
      chars_injected: 0,
      items: [],
      note: 'Read-only turn',
    }),
    makeTrace({
      id: 't-mem',
      hook_id: 'memory.recall',
      phase: 'pre_turn',
      status: 'ok',
      duration_ms: 4,
      cache_hit: true,
      chars_injected: 842,
      items: [
        { item_id: 'm1', title: 'Rule A', kind: 'pinned', score: null, reason: 'pinned' },
        { item_id: 'm2', title: 'Tip B', kind: 'ambient', score: 0.87, reason: 'hybrid match' },
      ],
    }),
    makeTrace({
      id: 't-skill',
      hook_id: 'skills.trigger',
      phase: 'pre_turn',
      status: 'timed_out',
      duration_ms: 2500,
      cache_hit: false,
      chars_injected: 0,
      items: [],
      note: 'Exceeded 2500ms timeout; failed open',
    }),
    makeTrace({
      id: 't-session',
      hook_id: 'memory.recall',
      phase: 'session_event',
      status: 'error',
      duration_ms: 11,
      cache_hit: false,
      chars_injected: 0,
      items: [],
      note: 'Cache invalidation retry',
    }),
  ];

  const summary = summarizeRunContextTraces(traces);
  assert.equal(summary.hookCount, 4);
  assert.equal(summary.totalDurationMs, 2517);
  assert.equal(summary.totalItemsInjected, 2);
  assert.equal(summary.totalCharsInjected, 842);
  assert.equal(summary.cacheHitCount, 1);
  assert.equal(summary.warningCount, 2);
  assert.equal(summary.hasWarnings, true);
  // Canonical phase ordering regardless of input order
  assert.deepEqual(summary.phasesPresent, ['pre_turn', 'post_turn', 'session_event']);
  assert.equal(summary.byPhase.pre_turn.length, 2);
  assert.equal(summary.byPhase.post_turn.length, 1);
  assert.equal(summary.byPhase.session_event.length, 1);
});

test('adaptLegacyRunMemoriesToTraces converts pre-M2 recall logs cleanly with pinned-first ordering and dedup', () => {
  assert.deepEqual(adaptLegacyRunMemoriesToTraces([], 'run-1', 'alpha'), []);

  const legacyEntries = [
    {
      id: 10,
      project_slug: 'alpha',
      memory_id: 'mem-amb',
      memory_title: 'FTS5 migration rule',
      memory_slug: 'fts5-migration',
      run_id: 'run-99',
      agent_id: 'worker-a',
      recall_mode: 'ambient',
      score: 0.84,
      reason: 'cosine + BM25',
      created_at: '2026-12-29T12:00:00Z',
    },
    {
      id: 11,
      project_slug: 'alpha',
      memory_id: 'mem-pin',
      memory_title: 'Never bypass hooks',
      memory_slug: 'never-bypass-hooks',
      run_id: 'run-99',
      agent_id: 'worker-a',
      recall_mode: 'pinned',
      score: null,
      reason: 'pinned rule',
      created_at: '2026-12-29T12:00:01Z',
    },
    {
      id: 12,
      project_slug: 'alpha',
      memory_id: 'mem-pin',
      memory_title: 'Never bypass hooks',
      memory_slug: 'never-bypass-hooks',
      run_id: 'run-99',
      agent_id: 'worker-a',
      recall_mode: 'pinned',
      score: null,
      reason: 'duplicate row ignored',
      created_at: '2026-12-29T12:00:02Z',
    },
  ];

  const adapted = adaptLegacyRunMemoriesToTraces(legacyEntries, 'run-99', 'alpha');
  assert.equal(adapted.length, 1);
  const trace = adapted[0];
  assert.equal(trace.hook_id, 'memory.recall');
  assert.equal(trace.phase, 'pre_turn');
  assert.equal(trace.status, 'ok');
  assert.equal(trace.run_id, 'run-99');
  assert.equal(trace.project_slug, 'alpha');
  assert.equal(isLegacyAdaptedTrace(trace), true);
  assert.equal(isLegacyAdaptedTrace(makeTrace({ id: 'trace-real', duration_ms: 0 })), false);
  assert.equal(trace.items.length, 2);
  // Pinned precedes ambient
  assert.equal(trace.items[0].item_id, 'mem-pin');
  assert.equal(trace.items[0].kind, 'pinned');
  assert.equal(trace.items[0].score, null);
  assert.equal(trace.items[1].item_id, 'mem-amb');
  assert.equal(trace.items[1].kind, 'ambient');
  assert.equal(trace.items[1].score, 0.84);
  assert.equal(trace.items[1].reason, 'cosine + BM25');

  const summary = summarizeRunContextTraces(adapted);
  assert.equal(summary.hookCount, 1);
  assert.equal(summary.totalItemsInjected, 2);
  assert.equal(summary.hasWarnings, false);
});

test('formatHookStatusMeta, formatHookPhaseMeta, formatTraceItemKindMeta, and metric formatters cover every state', () => {
  assert.equal(isHookWarningStatus('ok'), false);
  assert.equal(isHookWarningStatus('skipped'), false);
  assert.equal(isHookWarningStatus('disabled'), false);
  assert.equal(isHookWarningStatus('timed_out'), true);
  assert.equal(isHookWarningStatus('error'), true);

  const okFresh = formatHookStatusMeta('ok', false);
  assert.equal(okFresh.label, 'OK');
  assert.equal(okFresh.tone, 'success');
  assert.equal(okFresh.isWarning, false);

  const okCached = formatHookStatusMeta('ok', true);
  assert.equal(okCached.label, 'Cached');
  assert.equal(okCached.tone, 'accent');
  assert.equal(okCached.icon, 'now');
  assert.equal(okCached.isWarning, false);

  // Warning statuses take precedence even if cacheHit flag is true
  const timedOut = formatHookStatusMeta('timed_out', true);
  assert.equal(timedOut.label, 'Timed Out');
  assert.equal(timedOut.tone, 'warning');
  assert.equal(timedOut.isWarning, true);

  const errored = formatHookStatusMeta('error', false);
  assert.equal(errored.label, 'Error');
  assert.equal(errored.tone, 'danger');
  assert.equal(errored.isWarning, true);

  const skipped = formatHookStatusMeta('skipped', false);
  assert.equal(skipped.label, 'Skipped');
  assert.equal(skipped.tone, 'muted');
  assert.equal(skipped.isWarning, false);

  const disabled = formatHookStatusMeta('disabled', false);
  assert.equal(disabled.label, 'Disabled');
  assert.equal(disabled.tone, 'muted');
  assert.equal(disabled.isWarning, false);

  assert.equal(formatHookPhaseMeta('pre_turn').shortLabel, 'Pre-turn');
  assert.equal(formatHookPhaseMeta('pre_turn').tone, 'accent');
  assert.equal(formatHookPhaseMeta('post_turn').shortLabel, 'Post-turn');
  assert.equal(formatHookPhaseMeta('session_event').shortLabel, 'Session');

  assert.equal(formatTraceItemKindMeta('pinned').label, 'Pinned');
  assert.equal(formatTraceItemKindMeta('pinned').tone, 'accent');
  assert.equal(formatTraceItemKindMeta('ambient').label, 'Ambient');
  assert.equal(formatTraceItemKindMeta('ambient').tone, 'success');
  assert.equal(formatTraceItemKindMeta('skill').label, 'Skill');
  assert.equal(formatTraceItemKindMeta('checkpoint').label, 'Checkpoint');
  assert.equal(formatTraceItemKindMeta('custom_signal').label, 'Custom Signal');

  assert.equal(formatHookDurationMs(0), '0ms');
  assert.equal(formatHookDurationMs(42), '42ms');
  assert.equal(formatHookDurationMs(2500), '2.5s');
  assert.equal(formatHookDurationMs(12000), '12s');
  assert.equal(formatHookDurationMs(-5), '0ms');

  assert.equal(formatInjectedChars(0), '0 chars');
  assert.equal(formatInjectedChars(842), '842 chars');
  assert.equal(formatInjectedChars(8000), '8.0k chars');

  assert.equal(formatTraceScore(null), null);
  assert.equal(formatTraceScore(undefined), null);
  assert.equal(formatTraceScore(0.874), '87%');
  assert.equal(formatTraceScore(1.5), '1.50');
});

test('effective hook settings helpers compute defaults vs overrides and validate override drafts', () => {
  const defaultHook = makeHookDescriptor();
  assert.equal(effectivePriority(defaultHook), 100);
  assert.equal(effectiveTimeoutMs(defaultHook), 2500);
  assert.equal(effectiveCharBudget(defaultHook), 8000);
  assert.equal(hasHookOverrides(defaultHook), false);

  const defaultSummary = formatEffectiveHookSettings(defaultHook);
  assert.equal(defaultSummary.enabled, true);
  assert.equal(defaultSummary.hasOverrides, false);
  assert.equal(defaultSummary.summaryLine, 'Priority 100 · Timeout 2.5s · Budget 8.0k chars');

  const customHook = makeHookDescriptor({
    setting: {
      enabled: false,
      priority_override: 50,
      timeout_ms_override: 1200,
      char_budget_override: 4500,
    },
  });
  assert.equal(effectivePriority(customHook), 50);
  assert.equal(effectiveTimeoutMs(customHook), 1200);
  assert.equal(effectiveCharBudget(customHook), 4500);
  assert.equal(hasHookOverrides(customHook), true);

  const customSummary = formatEffectiveHookSettings(customHook);
  assert.equal(customSummary.enabled, false);
  assert.equal(customSummary.priorityOverridden, true);
  assert.equal(customSummary.timeoutOverridden, true);
  assert.equal(customSummary.charBudgetOverridden, true);
  assert.equal(customSummary.summaryLine, 'Priority 50 · Timeout 1.2s · Budget 4.5k chars');

  const draft = createHookOverridesDraft(customHook);
  assert.deepEqual(draft, {
    priorityText: '50',
    timeoutMsText: '1200',
    charBudgetText: '4500',
  });

  const valid = validateHookOverridesDraft(draft);
  assert.equal(valid.ok, true);
  if (valid.ok) {
    assert.deepEqual(valid.patch, {
      priority_override: 50,
      timeout_ms_override: 1200,
      char_budget_override: 4500,
    });
  }

  // Blank fields reset overrides back to null
  const reset = validateHookOverridesDraft({
    priorityText: ' ',
    timeoutMsText: '',
    charBudgetText: '',
  });
  assert.equal(reset.ok, true);
  if (reset.ok) {
    assert.deepEqual(reset.patch, {
      priority_override: null,
      timeout_ms_override: null,
      char_budget_override: null,
    });
  }

  // Invalid inputs rejected cleanly (aligned with bridge-core bounds: timeout 100..15000, budget 1..32000)
  assert.equal(
    validateHookOverridesDraft({ priorityText: '-1', timeoutMsText: '', charBudgetText: '' }).ok,
    false,
  );
  assert.equal(
    validateHookOverridesDraft({ priorityText: '', timeoutMsText: '99', charBudgetText: '' }).ok,
    false,
  );
  assert.equal(
    validateHookOverridesDraft({ priorityText: '', timeoutMsText: '15001', charBudgetText: '' }).ok,
    false,
  );
  assert.equal(
    validateHookOverridesDraft({ priorityText: '', timeoutMsText: '100', charBudgetText: '0' }).ok,
    false,
  );
  assert.equal(
    validateHookOverridesDraft({ priorityText: '', timeoutMsText: '2500', charBudgetText: '12.5' })
      .ok,
    false,
  );
  assert.equal(
    validateHookOverridesDraft({
      priorityText: '',
      timeoutMsText: '2500',
      charBudgetText: '32001',
    }).ok,
    false,
  );
  // Boundary values accepted
  assert.equal(
    validateHookOverridesDraft({
      priorityText: '0',
      timeoutMsText: '100',
      charBudgetText: '1',
    }).ok,
    true,
  );
  assert.equal(
    validateHookOverridesDraft({
      priorityText: '65535',
      timeoutMsText: '15000',
      charBudgetText: '32000',
    }).ok,
    true,
  );
});

test('canManageProjectHooks strictly enforces admin role RBAC', () => {
  assert.equal(canManageProjectHooks({ role: 'admin' }), true);
  assert.equal(canManageProjectHooks({ role: 'agent' }), false);
  assert.equal(canManageProjectHooks({ role: 'read_only' }), false);
  assert.equal(canManageProjectHooks(null), false);
  assert.equal(canManageProjectHooks(undefined), false);
});

test('normalizers and unsupported/abort guards handle partial payloads and older hubs cleanly', () => {
  const traceResp = normalizeRunContextTraceResponse(
    {
      run_id: 'run-7',
      project_slug: 'beta',
      traces: [
        {
          id: 'tr-1',
          hook_id: 'memory.recall',
          phase: 'pre_turn',
          status: 'ok',
          duration_ms: 3,
          cache_hit: true,
          chars_injected: 512,
          items: [
            { item_id: 'm1', title: 'Pinned rule', kind: 'pinned', score: null, reason: 'pinned' },
            { item_id: '', title: '' },
          ],
        },
        { id: 'bad-no-hook-id' },
      ],
    },
    'fallback-run',
    'fallback-proj',
  );
  assert.equal(traceResp.run_id, 'run-7');
  assert.equal(traceResp.project_slug, 'beta');
  assert.equal(traceResp.traces.length, 1);
  assert.equal(traceResp.traces[0].items.length, 1);

  const settingsResp = normalizeProjectHooksSettingsResponse(
    {
      project_slug: 'beta',
      hooks: [
        {
          hook_id: 'memory.recall',
          display_name: 'Project Memory Recall',
          description: 'Recall memories',
          phases: ['pre_turn', 'unknown_phase', 'session_event'],
          default_priority: 100,
          default_timeout_ms: 2500,
          default_char_budget: 8000,
        },
      ],
    },
    'beta',
  );
  assert.equal(settingsResp.project_slug, 'beta');
  assert.equal(settingsResp.hooks.length, 1);
  assert.deepEqual(settingsResp.hooks[0].phases, ['pre_turn', 'session_event']);
  assert.equal(settingsResp.hooks[0].setting.enabled, true);

  assert.equal(normalizeProjectHookDescriptor(null, 'beta'), null);

  assert.equal(isUnsupportedContextHooksError({ status: 404 }), true);
  assert.equal(isUnsupportedContextHooksError({ status: 405 }), true);
  assert.equal(isUnsupportedContextHooksError({ status: 501 }), true);
  assert.equal(isUnsupportedContextHooksError({ status: 403 }), false);
  assert.equal(isUnsupportedContextHooksError({ status: 500 }), false);
  assert.equal(isUnsupportedContextHooksError(null), false);

  const abortErr = new Error('aborted');
  abortErr.name = 'AbortError';
  assert.equal(isAbortError(abortErr), true);
  assert.equal(isAbortError(new Error('network down')), false);
});

test('API client, LiveRunCard, ProjectHooksCard, and ProjectDetailView wire M2 Context Hooks cleanly', () => {
  const apiSrc = readFileSync(new URL('../src/lib/api.ts', import.meta.url), 'utf8');
  for (const method of [
    'listRunMemories:',
    'listRunContextTrace:',
    'listProjectHookSettings:',
    'updateProjectHookSetting:',
  ]) {
    assert.ok(apiSrc.includes(method), `api.ts missing ${method}`);
  }
  assert.match(apiSrc, /\/api\/runs\/\$\{encodeURIComponent\(runId\)\}\/context-trace/);
  assert.match(apiSrc, /\/api\/projects\/\$\{encodeURIComponent\(projectSlug\)\}\/hooks\/settings/);

  const runCardSrc = readFileSync(
    new URL('../src/components/live-run-card.tsx', import.meta.url),
    'utf8',
  );
  assert.match(runCardSrc, /listRunContextTrace/);
  assert.match(runCardSrc, /listRunMemories/);
  assert.match(runCardSrc, /AbortController/);
  assert.match(runCardSrc, /activeRunIdRef/);
  assert.match(runCardSrc, /RunContextTracePanel/);

  const hooksCardSrc = readFileSync(
    new URL('../src/components/settings/project-hooks-card.tsx', import.meta.url),
    'utf8',
  );
  assert.match(hooksCardSrc, /activeProjectSlugRef/);
  assert.match(hooksCardSrc, /reqSeqRef/);
  assert.match(hooksCardSrc, /canManageProjectHooks/);
  assert.match(hooksCardSrc, /BridgeSwitch/);
  assert.match(hooksCardSrc, /BridgeTextInput/);
  assert.match(hooksCardSrc, /isUnsupportedContextHooksError/);

  const detailSrc = readFileSync(
    new URL('../src/components/settings/project-detail-view.tsx', import.meta.url),
    'utf8',
  );
  assert.match(detailSrc, /ProjectHooksCard/);
  assert.match(detailSrc, /<ProjectHooksCard projectSlug=\{project\.slug\}/);
});
