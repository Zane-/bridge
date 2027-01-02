// Run from app/: node --test tests/flow-proposals.test.mjs  (Node 22.18+ strips TS directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildProposalRunVerdict,
  formatFlowFixProposalMarker,
  formatPatchOpSummaryLine,
  formatShortRunId,
  getProposalStatusMeta,
  hasFlowFixProposalMarker,
  mergeEmbeddedAndHydratedProposal,
  normalizeProposalStatus,
  parseFlowFixProposals,
  summarizeProposalPatchOp,
  summarizeProposalPatchOps,
} from '../src/lib/flow-proposals.ts';

test('parseFlowFixProposals leaves regular messages untouched', () => {
  const plain = 'I investigated the failure.\n\nEverything looks fine in `step_2`.';
  assert.equal(hasFlowFixProposalMarker(plain), false);
  const parsed = parseFlowFixProposals(plain);
  assert.equal(parsed.cleanedBody, plain);
  assert.deepEqual(parsed.proposals, []);
});

test('parseFlowFixProposals extracts HTML comment marker and strips it cleanly', () => {
  const payload = {
    id: 'fprop-101',
    flow_id: 'ci-pr-guard',
    flow_name: 'CI PR Guard',
    run_id: 'frun-fail-42',
    failed_step_id: 'run_tests',
    title: 'Increase test timeout and add retry backoff',
    diagnosis: 'The cargo test step hit the 30s default timeout on cold cache builds.',
    status: 'proposed',
    ops: [
      {
        op: 'update_step',
        step_id: 'run_tests',
        with: { timeout_secs: 180, command: 'cargo test --lib' },
      },
    ],
  };
  const body = [
    'I traced the failure to a 30s timeout during cold builds.',
    '',
    formatFlowFixProposalMarker(payload),
    '',
    'Tap **Dry Run Fix** below to validate against the failed event.',
  ].join('\n');

  assert.equal(hasFlowFixProposalMarker(body), true);
  const parsed = parseFlowFixProposals(body);
  assert.equal(parsed.proposals.length, 1);
  assert.equal(parsed.proposals[0].id, 'fprop-101');
  assert.equal(parsed.proposals[0].flow_id, 'ci-pr-guard');
  assert.equal(parsed.proposals[0].flow_name, 'CI PR Guard');
  assert.equal(parsed.proposals[0].failed_step_id, 'run_tests');
  assert.equal(parsed.proposals[0].status, 'proposed');
  assert.equal(parsed.proposals[0].ops?.length, 1);
  assert.equal(
    parsed.cleanedBody,
    'I traced the failure to a 30s timeout during cold builds.\n\nTap **Dry Run Fix** below to validate against the failed event.',
  );
  assert.equal(parsed.cleanedBody.includes('bridge-flow-proposal'), false);
});

test('parseFlowFixProposals supports multiline HTML comments and fenced bridge-flow-proposal blocks', () => {
  const body = [
    'Here is a two-part fix proposal:',
    '',
    '```bridge-flow-proposal',
    JSON.stringify(
      {
        id: 'fprop-fence-1',
        flow_id: 'release-check',
        run_id: 'frun-99',
        title: 'Add guard step before deploy',
        diagnosis: 'Missing health check step before traffic cutover.',
        ops: [
          {
            op: 'insert_step',
            index: 1,
            step: {
              id: 'health_check',
              name: 'Health Check',
              use: 'dev.http_check',
              with: { url: 'https://example.test/health' },
            },
          },
        ],
      },
      null,
      2,
    ),
    '```',
    '',
    '<!-- bridge-flow-proposal:',
    JSON.stringify({
      id: 'fprop-comment-2',
      flow_id: 'release-check',
      run_id: 'frun-99',
      title: 'Remove redundant cleanup step',
      status: 'DryRunPassed',
      dry_run_id: 'frun-dry-2',
      dry_run_summary: 'Simulated 3 steps cleanly.',
      ops: [{ op: 'remove_step', step_id: 'stale_cleanup' }],
    }),
    '-->',
  ].join('\n');

  const parsed = parseFlowFixProposals(body);
  assert.equal(parsed.cleanedBody, 'Here is a two-part fix proposal:');
  assert.equal(parsed.proposals.length, 2);
  assert.equal(parsed.proposals[0].id, 'fprop-fence-1');
  assert.equal(parsed.proposals[1].id, 'fprop-comment-2');
  assert.equal(parsed.proposals[1].status, 'dry_run_passed');
  assert.equal(parsed.proposals[1].dry_run_id, 'frun-dry-2');
});

test('parseFlowFixProposals ignores malformed JSON, missing id, and markers inside normal code blocks', () => {
  const body = [
    'Malformed comment should stay untouched:',
    '<!-- bridge-flow-proposal:{not-valid-json -->',
    '',
    'Missing id should stay untouched:',
    '<!-- bridge-flow-proposal:{"title":"No ID"} -->',
    '',
    'Documentation example inside markdown fence should stay untouched:',
    '```markdown',
    '<!-- bridge-flow-proposal:{"id":"fprop-doc-example","title":"Example"} -->',
    '```',
    '',
    'Malformed fenced proposal should stay untouched:',
    '```bridge-flow-proposal',
    '{ broken json',
    '```',
  ].join('\n');

  const parsed = parseFlowFixProposals(body);
  assert.deepEqual(parsed.proposals, []);
  assert.equal(parsed.cleanedBody, body);
});

test('parseFlowFixProposals deduplicates repeated proposal IDs while merging richer fields', () => {
  const body = [
    '<!-- bridge-flow-proposal:{"id":"fprop-dup","flow_id":"ci"} -->',
    'Updated details below:',
    '<!-- bridge-flow-proposal:{"id":"fprop-dup","title":"Fix cache key","ops":[{"op":"remove_step","step_id":"old"}]} -->',
  ].join('\n\n');

  const parsed = parseFlowFixProposals(body);
  assert.equal(parsed.proposals.length, 1);
  assert.equal(parsed.proposals[0].id, 'fprop-dup');
  assert.equal(parsed.proposals[0].flow_id, 'ci');
  assert.equal(parsed.proposals[0].title, 'Fix cache key');
  assert.equal(parsed.proposals[0].ops?.length, 1);
  assert.equal(parsed.cleanedBody, 'Updated details below:');
});

test('parseFlowFixProposals unwraps nested { proposal: {...} } payloads and proposal_id aliases', () => {
  const body =
    'Ready to test.\n\n<!-- bridge-flow-fix-proposal:{"proposal":{"proposal_id":"fprop-nested","step_id":"lint","summary":"Fix lint args","ops_count":2}} -->';
  const parsed = parseFlowFixProposals(body);
  assert.equal(parsed.cleanedBody, 'Ready to test.');
  assert.equal(parsed.proposals.length, 1);
  assert.equal(parsed.proposals[0].id, 'fprop-nested');
  assert.equal(parsed.proposals[0].failed_step_id, 'lint');
  assert.equal(parsed.proposals[0].diagnosis, 'Fix lint args');
  assert.equal(parsed.proposals[0].ops_count, 2);
});

test('summarizeProposalPatchOps formats all FlowPatchOp kinds cleanly', () => {
  const ops = [
    {
      op: 'insert_step',
      index: 2,
      parent_step_id: 'branch_1',
      lane: 'then',
      step: {
        id: 'notify_team',
        name: 'Notify Team',
        use: 'bridge.post_message',
        with: { channel: 'ops' },
      },
    },
    {
      op: 'update_step',
      step_id: 'run_tests',
      name: 'Run Unit Tests',
      with: { timeout_secs: 180, retries: 2, filter: 'flows', extra: true },
    },
    {
      op: 'move_step',
      step_id: 'lint_step',
      to_index: 0,
    },
    {
      op: 'remove_step',
      step_id: 'obsolete_step',
    },
    {
      op: 'upsert_draft_block',
      block: {
        id: 'custom.check_env',
        name: 'Check Env',
      },
    },
    {
      op: 'remove_draft_block',
      block_id: 'custom.old_block',
    },
    {
      op: 'set_trigger',
      use: 'github.pr_event',
      with: { ignore_drafts: true },
    },
    {
      op: 'set_meta',
      name: 'CI Guard v2',
      enabled: true,
    },
  ];

  const summaries = summarizeProposalPatchOps(ops);
  assert.equal(summaries.length, 8);

  assert.equal(summaries[0].symbol, '+');
  assert.equal(summaries[0].kind, 'add');
  assert.match(summaries[0].label, /^Insert step "Notify Team" \(notify_team\)$/);
  assert.match(summaries[0].detail ?? '', /bridge\.post_message/);
  assert.match(summaries[0].detail ?? '', /in branch_1\.then at #3/);

  assert.equal(summaries[1].symbol, '~');
  assert.equal(summaries[1].kind, 'update');
  assert.equal(summaries[1].label, 'Update step run_tests');
  assert.match(summaries[1].detail ?? '', /timeout_secs=180/);
  assert.match(summaries[1].detail ?? '', /\+1 more/);

  assert.equal(summaries[2].symbol, '⇅');
  assert.equal(summaries[2].kind, 'move');
  assert.equal(summaries[2].label, 'Move step lint_step');
  assert.equal(summaries[2].detail, 'to #1');

  assert.equal(summaries[3].symbol, '-');
  assert.equal(summaries[3].kind, 'remove');
  assert.equal(summaries[3].label, 'Remove step obsolete_step');

  assert.equal(summaries[4].symbol, '✦');
  assert.equal(summaries[4].kind, 'meta');
  assert.equal(summaries[4].label, 'Update draft block "Check Env"');
  assert.equal(summaries[4].detail, 'custom.check_env');

  assert.equal(summaries[5].symbol, '-');
  assert.equal(summaries[5].label, 'Remove draft block custom.old_block');

  assert.equal(summaries[6].symbol, '~');
  assert.equal(summaries[6].label, 'Update trigger');
  assert.match(summaries[6].detail ?? '', /github\.pr_event/);

  assert.equal(summaries[7].symbol, '✦');
  assert.equal(summaries[7].label, 'Update flow settings');
  assert.match(summaries[7].detail ?? '', /name="CI Guard v2"/);

  assert.equal(
    formatPatchOpSummaryLine(summarizeProposalPatchOp(ops[3])),
    '- Remove step obsolete_step',
  );
  assert.match(
    formatPatchOpSummaryLine(summaries[2]),
    /^⇅ Move step lint_step \(to #1\)$/,
  );
});

test('summarizeProposalPatchOps and marker escaping support Rust bridge-core wire field names', () => {
  const rustProposal = {
    id: 'fprop-rust-1',
    project_slug: 'bridge',
    flow_id: 'pr-guard',
    run_id: 'frun-rust-9',
    failed_step_id: 'verify',
    title: 'Fix arrow --> escaping & Rust wire patch ops',
    diagnosis: 'Step `a --> b` failed due to missing inputs.',
    status: 'proposed',
    ops: [
      {
        op: 'insert_step',
        parent_step_id: 'if_ok',
        branch: 'then',
        after_step_id: 'fetch_pr',
        step: {
          id: 'guard_step',
          name: 'Guard Step',
          use: 'dev.shell',
          with: { command: 'true' },
        },
      },
      {
        op: 'update_step',
        step_id: 'verify',
        inputs: { timeout_secs: 120 },
        when: '{{ steps.fetch_pr.ok }}',
      },
      {
        op: 'move_step',
        step_id: 'notify',
        target_parent_id: 'if_ok',
        branch: 'else',
        after_step_id: '',
      },
      {
        op: 'set_trigger',
        trigger_id: 'github.pr_event',
        config: { ignore_drafts: false },
      },
      {
        op: 'upsert_draft_block',
        block_markdown: '---\nid: custom.env_check\nname: Env Check\n---\nCheck env.',
      },
    ],
  };

  const marker = formatFlowFixProposalMarker(rustProposal);
  assert.equal(marker.includes('--\\u003e'), true);
  const parsed = parseFlowFixProposals(`Diagnosis note.\n\n${marker}`);
  assert.equal(parsed.cleanedBody, 'Diagnosis note.');
  assert.equal(parsed.proposals.length, 1);
  assert.equal(parsed.proposals[0].title, 'Fix arrow --> escaping & Rust wire patch ops');
  assert.equal(parsed.proposals[0].diagnosis, 'Step `a --> b` failed due to missing inputs.');

  const summaries = summarizeProposalPatchOps(parsed.proposals[0].ops);
  assert.equal(summaries.length, 5);
  assert.match(summaries[0].detail ?? '', /in if_ok\.then after fetch_pr/);
  assert.match(summaries[1].detail ?? '', /timeout_secs=120/);
  assert.match(summaries[1].detail ?? '', /when="\{\{ steps\.fetch_pr\.ok \}\}"/);
  assert.equal(summaries[2].detail, 'in if_ok.else at start');
  assert.equal(summaries[2].detail?.includes('NaN'), false);
  assert.match(summaries[3].detail ?? '', /github\.pr_event · ignore_drafts=false/);
  assert.equal(summaries[4].label, 'Update draft block "Env Check"');
  assert.equal(summaries[4].detail, 'custom.env_check');
});

test('normalizeProposalStatus and getProposalStatusMeta cover all status states', () => {
  assert.equal(normalizeProposalStatus('Proposed'), 'proposed');
  assert.equal(normalizeProposalStatus('DryRunPassed'), 'dry_run_passed');
  assert.equal(normalizeProposalStatus('dry_run_failed'), 'dry_run_failed');
  assert.equal(normalizeProposalStatus('Applied'), 'applied');
  assert.equal(normalizeProposalStatus('dismissed'), 'dismissed');
  assert.equal(normalizeProposalStatus('unknown_state'), 'proposed');

  assert.deepEqual(getProposalStatusMeta('proposed'), {
    status: 'proposed',
    label: 'Proposed',
    tone: 'accent',
    icon: 'sparkles',
  });
  assert.deepEqual(getProposalStatusMeta('dry_run_passed'), {
    status: 'dry_run_passed',
    label: 'Dry-Run Passed',
    tone: 'success',
    icon: 'check-circle',
  });
  assert.deepEqual(getProposalStatusMeta('dry_run_failed'), {
    status: 'dry_run_failed',
    label: 'Dry-Run Failed',
    tone: 'danger',
    icon: 'x-circle',
  });
  assert.deepEqual(getProposalStatusMeta('applied'), {
    status: 'applied',
    label: 'Applied',
    tone: 'success',
    icon: 'check',
  });
  assert.deepEqual(getProposalStatusMeta('dismissed'), {
    status: 'dismissed',
    label: 'Dismissed',
    tone: 'muted',
    icon: 'close',
  });
});

test('mergeEmbeddedAndHydratedProposal prefers live hydrated state while preserving fallback metadata', () => {
  const embedded = {
    id: 'fprop-1',
    flow_id: 'pr-verify',
    flow_name: 'PR Verify',
    run_id: 'frun-1',
    failed_step_id: 'cargo_test',
    title: 'Fix test flag',
    diagnosis: 'Use --all-targets',
    status: 'proposed',
    ops: [{ op: 'remove_step', step_id: 'bad_step' }],
  };

  const initial = mergeEmbeddedAndHydratedProposal(embedded, null);
  assert.equal(initial.status, 'proposed');
  assert.equal(initial.flow_name, 'PR Verify');
  assert.equal(initial.ops.length, 1);

  const hydrated = {
    id: 'fprop-1',
    project_slug: 'bridge',
    flow_id: 'pr-verify',
    flow_name: null,
    run_id: 'frun-1',
    failed_step_id: null,
    title: 'Fix test flag',
    diagnosis: 'Use --all-targets',
    ops: [
      { op: 'update_step', step_id: 'cargo_test', with: { command: 'cargo test --all-targets' } },
    ],
    status: 'applied',
    dry_run_id: 'frun-dry-1',
    dry_run_summary: '4 steps simulated without errors',
    applied_run_id: 'frun-replay-1',
    created_at: '2027-01-02T00:00:00Z',
    updated_at: '2027-01-02T00:05:00Z',
  };

  const merged = mergeEmbeddedAndHydratedProposal(embedded, hydrated);
  assert.equal(merged.status, 'applied');
  assert.equal(merged.applied_run_id, 'frun-replay-1');
  assert.equal(merged.flow_name, 'PR Verify');
  assert.equal(merged.failed_step_id, 'cargo_test');
  assert.equal(merged.ops[0].op, 'update_step');
});

test('buildProposalRunVerdict and formatShortRunId summarize dry-run and apply outcomes cleanly', () => {
  assert.equal(formatShortRunId('frun-123456'), 'frun-123456');
  assert.equal(
    formatShortRunId('frun-0123456789abcdef9999'),
    'frun-012345678…',
  );

  const passedDryRun = buildProposalRunVerdict({
    mode: 'dry_run',
    status: 'dry_run_passed',
    summaryText: 'All steps passed simulation',
    detail: {
      run: {
        id: 'frun-dry-10',
        flow_id: 'ci',
        project_slug: 'bridge',
        status: 'simulated',
        is_dry_run: true,
        mutation_plan: [],
        started_at: '2027-01-02T00:00:00Z',
        duration_ms: 240,
        total_tokens: 0,
        cost_usd: 0,
      },
      events: [
        { id: 'e1', run_id: 'frun-dry-10', seq: 1, step_id: 's1', block_id: 'b1', state: 'simulated', attempt: 1, raw_inputs: {}, resolved_inputs: {}, trace: [], redacted_secrets: [], duration_ms: 100, tokens_used: 0, cost_usd: 0 },
        { id: 'e2', run_id: 'frun-dry-10', seq: 2, step_id: 's2', block_id: 'b2', state: 'simulated', attempt: 1, raw_inputs: {}, resolved_inputs: {}, trace: [], redacted_secrets: [], duration_ms: 140, tokens_used: 0, cost_usd: 0 },
      ],
    },
  });
  assert.equal(passedDryRun.tone, 'success');
  assert.equal(passedDryRun.headline, 'Dry-Run Passed');
  assert.equal(passedDryRun.metaLine, '2 steps · Simulated · 240ms');
  assert.equal(passedDryRun.summaryText, 'All steps passed simulation');
  assert.equal(passedDryRun.errorMessage, null);

  const failedDryRun = buildProposalRunVerdict({
    mode: 'dry_run',
    status: 'dry_run_failed',
    detail: {
      run: {
        id: 'frun-dry-11',
        flow_id: 'ci',
        project_slug: 'bridge',
        status: 'failed',
        is_dry_run: true,
        mutation_plan: [],
        started_at: '2027-01-02T00:00:00Z',
        duration_ms: 1500,
        total_tokens: 0,
        cost_usd: 0,
        error: { message: 'Missing required input `repo`' },
      },
      events: [
        { id: 'e1', run_id: 'frun-dry-11', seq: 1, step_id: 's1', block_id: 'b1', state: 'failed', attempt: 1, raw_inputs: {}, resolved_inputs: {}, trace: [], redacted_secrets: [], duration_ms: 1500, tokens_used: 0, cost_usd: 0 },
      ],
    },
  });
  assert.equal(failedDryRun.tone, 'danger');
  assert.equal(failedDryRun.headline, 'Dry-Run Failed');
  assert.equal(failedDryRun.metaLine, '1 step · Failed · 1.5s');
  assert.equal(failedDryRun.errorMessage, 'Missing required input `repo`');

  const hydratedApplied = buildProposalRunVerdict({
    mode: 'apply',
    status: 'applied',
    summaryText: 'Patched flow and replayed from run_tests',
  });
  assert.equal(hydratedApplied.tone, 'success');
  assert.equal(hydratedApplied.headline, 'Applied & Replayed');
  assert.equal(hydratedApplied.summaryText, 'Patched flow and replayed from run_tests');
});
