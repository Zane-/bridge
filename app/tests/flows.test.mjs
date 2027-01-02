// Run from app/: node --test tests/flows.test.mjs  (Node 22.18+ strips TS directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import { mergeDictationTranscript } from '../src/lib/dictation.ts';
import {
  FLOW_CATEGORY_META,
  FLOW_RUNTIME_META,
  FLOW_SIDE_EFFECT_META,
  FLOW_STATE_META,
  buildFlowGraphLayout,
  clampCopilotDrawerHeight,
  computeCopilotDrawerBounds,
  computeCopilotTabBarClearance,
  computeDragTargetIndex,
  computeTabBarBottomInset,
  countNeedsYouFlows,
  deriveFlowRuntime,
  extractMagicVarRefs,
  filterFlowsByTab,
  findFlowStep,
  flattenFlowSteps,
  formatDurationMs,
  formatFlowBudgetSummary,
  formatFlowDurationSeconds,
  formatGraphEdgeLabel,
  formatLastEventSummary,
  generateBlockYamlMarkdown,
  getStepLanes,
  getUpstreamMagicVariables,
  insertMagicVariableValue,
  reorderTopLevelSteps,
  resolveCopilotDrawerSnap,
  serializeFlowSpecToYaml,
  validateFlowSpec,
} from '../src/lib/flows-helpers.ts';

function sampleBlocks() {
  const blocks = [
    {
      id: 'github.pr_event',
      version: '1.0.0',
      kind: 'trigger',
      name: 'GitHub PR Event',
      description: 'Fires when a PR opens or pushes a new commit.',
      category: 'github',
      icon: 'code-branch',
      color: '#a78bfa',
      runtime: 'deterministic',
      handler: 'builtin://triggers/github/pr_event',
      side_effects: 'read_only',
      dry_run: { mode: 'execute_readonly', summary_template: 'Trigger on PR event' },
      inputs: {
        events: {
          type: 'enum<opened|synchronize|changes_requested>[]',
          required: true,
          default: ['opened', 'synchronize'],
          ui: { widget: 'multiselect', group: 'Trigger Scope' },
        },
        ignore_drafts: {
          type: 'boolean',
          default: true,
          ui: { widget: 'toggle', group: 'Trigger Scope' },
        },
      },
      outputs: {
        pr: { type: 'PullRequest', description: 'Live PR metadata' },
        repo: { type: 'string', description: 'Repository slug' },
      },
    },
    {
      id: 'git.diff_summary',
      version: '1.0.0',
      kind: 'action',
      name: 'Diff Summary',
      description: 'Computes a redacted diff summary.',
      category: 'github',
      icon: 'code-branch',
      color: '#a78bfa',
      runtime: 'deterministic',
      handler: 'builtin://actions/git/diff_summary',
      side_effects: 'read_only',
      dry_run: { mode: 'execute_readonly', summary_template: 'Compute diff summary' },
      inputs: {
        head_sha: { type: 'sha', required: true, ui: { widget: 'magic_var', supports_magic_vars: true } },
      },
      outputs: {
        diff: { type: 'DiffSummary' },
        total_files: { type: 'integer' },
      },
    },
    {
      id: 'agent.review_diff',
      version: '1.0.0',
      kind: 'action',
      name: 'Cross-Model Diff Review',
      description: 'Performs opposite-model-family review.',
      category: 'agent',
      icon: 'sparkles',
      color: '#f59e0b',
      runtime: 'hybrid',
      handler: 'builtin://actions/agent/review_diff',
      side_effects: 'read_only',
      dry_run: { mode: 'execute_readonly', summary_template: 'Review diff read-only' },
      inputs: {
        diff: { type: 'DiffSummary', required: true, ui: { widget: 'magic_var', supports_magic_vars: true } },
        rubric: { type: 'markdown?', ui: { widget: 'textarea', supports_magic_vars: true } },
      },
      outputs: {
        verdict: { type: 'enum<approved|changes_requested|commented>' },
        findings: { type: 'ReviewFinding[]' },
        max_severity: { type: 'enum<none|low|medium|high|critical>' },
      },
    },
    {
      id: 'logic.if_else',
      version: '1.0.0',
      kind: 'action',
      name: 'If / Else Branch',
      description: 'Branches on a boolean predicate.',
      category: 'logic',
      icon: 'code-branch',
      color: '#94a3b8',
      runtime: 'deterministic',
      handler: 'builtin://logic/if_else',
      side_effects: 'none',
      dry_run: { mode: 'execute_readonly', summary_template: 'Evaluate condition' },
      inputs: {
        condition: { type: 'string', required: true, ui: { widget: 'code', supports_magic_vars: true } },
      },
      outputs: {
        branch: { type: 'enum<then|else>' },
      },
    },
    {
      id: 'github.post_review',
      version: '1.0.0',
      kind: 'action',
      name: 'Post GitHub Review',
      description: 'Submits review verdict and findings to GitHub.',
      category: 'github',
      icon: 'code-branch',
      color: '#a78bfa',
      runtime: 'deterministic',
      handler: 'builtin://actions/github/post_review',
      side_effects: 'external_write',
      dry_run: { mode: 'simulate', summary_template: 'Would post PR review' },
      inputs: {
        verdict: { type: 'enum<approved|changes_requested|commented>', required: true },
        summary: { type: 'markdown', ui: { widget: 'textarea', supports_magic_vars: true } },
      },
      outputs: {
        review_id: { type: 'string' },
      },
    },
    {
      id: 'bridge.thread_post',
      version: '1.0.0',
      kind: 'action',
      name: 'Post to Bridge Thread',
      description: 'Posts a message into a Bridge channel.',
      category: 'bridge',
      icon: 'layers',
      color: '#2dd4bf',
      runtime: 'deterministic',
      handler: 'builtin://actions/bridge/thread_post',
      side_effects: 'bridge_write',
      dry_run: { mode: 'simulate', summary_template: 'Would post message' },
      inputs: {
        channel: { type: 'string', required: true, ui: { widget: 'channel_picker' } },
        body: { type: 'markdown', required: true, ui: { widget: 'textarea', supports_magic_vars: true } },
      },
      outputs: {
        seq: { type: 'integer' },
      },
    },
  ];
  return new Map(blocks.map((b) => [b.id, b]));
}

function sampleSpec() {
  return {
    schema: 'bridge-flow/v1',
    id: 'pr-guardian',
    version: '1.0.0',
    name: 'PR Guardian',
    description: 'Verify and cross-model review PRs.',
    enabled: true,
    source: 'builtin',
    builtin_id: 'pr-guardian',
    category: 'github',
    tags: ['github', 'reviews'],
    trigger: {
      use: 'github.pr_event',
      with: { events: ['opened', 'synchronize'], ignore_drafts: true },
    },
    steps: [
      {
        id: 'diff',
        name: 'Compute Diff Summary',
        use: 'git.diff_summary',
        with: { head_sha: '{{trigger.pr.head_sha}}' },
      },
      {
        id: 'review',
        name: 'Cross-Model Diff Review',
        use: 'agent.review_diff',
        with: { diff: '{{steps.diff.output.diff}}' },
      },
      {
        id: 'risk_gate',
        name: 'Risk Gate',
        use: 'logic.if_else',
        with: { condition: 'steps.review.output.max_severity == "critical"' },
        branches: {
          then: [
            {
              id: 'post_changes',
              name: 'Request Changes',
              use: 'github.post_review',
              with: {
                verdict: 'changes_requested',
                summary: '{{steps.review.output.summary}}',
              },
            },
          ],
          else: [
            {
              id: 'notify_ok',
              name: 'Notify Ready',
              use: 'bridge.thread_post',
              with: {
                channel: 'reviews',
                body: 'PR #{{trigger.pr.number}} passed review.',
              },
            },
          ],
        },
      },
    ],
  };
}

// ---------- 1. Magic Variable Extraction & Insertion ----------

test('extractMagicVarRefs parses trigger, steps, vars, secrets, flow, item, index, error, and bare conditions', () => {
  const refs = extractMagicVarRefs({
    pr: '{{trigger.pr.number}}',
    diff: '{{steps.diff.output.diff}}',
    nested: ['prefix {{vars.retries}}', { secret: '{{secrets.GITHUB_TOKEN}}', flow: '{{flow.project_slug}}' }],
    loop: '{{item.file}} at {{index}}',
    err: '{{error.message}}',
    cond: '!steps.verify.output.all_passed && steps.review.output.risk_score > 70',
  });

  assert.ok(refs.some((r) => r.root === 'trigger' && r.fieldPath === 'pr.number'));
  assert.ok(refs.some((r) => r.root === 'steps' && r.stepId === 'diff' && r.fieldPath === 'diff'));
  assert.ok(refs.some((r) => r.root === 'vars' && r.fieldPath === 'retries'));
  assert.ok(refs.some((r) => r.root === 'secrets' && r.fieldPath === 'GITHUB_TOKEN'));
  assert.ok(refs.some((r) => r.root === 'flow' && r.fieldPath === 'project_slug'));
  assert.ok(refs.some((r) => r.root === 'item' && r.fieldPath === 'file'));
  assert.ok(refs.some((r) => r.root === 'index'));
  assert.ok(refs.some((r) => r.root === 'error' && r.fieldPath === 'message'));
  assert.ok(refs.some((r) => r.root === 'steps' && r.stepId === 'verify' && r.fieldPath === 'all_passed'));
  assert.ok(refs.some((r) => r.root === 'steps' && r.stepId === 'review' && r.fieldPath === 'risk_score'));
});

test('insertMagicVariableValue appends in prose/textarea/code fields and replaces in scalar fields', () => {
  assert.equal(
    insertMagicVariableValue('Review failed on', '{{trigger.pr.number}}', 'body', 'textarea'),
    'Review failed on {{trigger.pr.number}}',
  );
  // Avoid duplicating an expression already present in prose
  assert.equal(
    insertMagicVariableValue('PR {{trigger.pr.number}}', '{{trigger.pr.number}}', 'body', 'textarea'),
    '{{trigger.pr.number}}',
  );
  // Single-value scalar field replaces existing value cleanly
  assert.equal(
    insertMagicVariableValue('old_sha', '{{trigger.pr.head_sha}}', 'head_sha', 'magic_var'),
    '{{trigger.pr.head_sha}}',
  );
});

test('getUpstreamMagicVariables exposes only strictly dominating upstream steps + trigger + flow context', () => {
  const blocks = sampleBlocks();
  const spec = sampleSpec();

  const triggerOnly = getUpstreamMagicVariables(spec, '__trigger__', blocks);
  assert.equal(triggerOnly.length, 1);
  assert.equal(triggerOnly[0].source_id, '__trigger__');

  const forReview = getUpstreamMagicVariables(spec, 'review', blocks);
  const sourceIds = forReview.map((g) => g.source_id);
  assert.deepEqual(sourceIds, ['__trigger__', 'diff', '__flow__']);

  // Inside `then` branch, both `diff`, `review`, and `risk_gate` dominate `post_changes`,
  // while sibling `else` step `notify_ok` is NOT visible.
  const forPostChanges = getUpstreamMagicVariables(spec, 'post_changes', blocks);
  const postSources = forPostChanges.map((g) => g.source_id);
  assert.ok(postSources.includes('diff'));
  assert.ok(postSources.includes('review'));
  assert.ok(postSources.includes('risk_gate'));
  assert.ok(!postSources.includes('notify_ok'));
});

// ---------- 2. Flow Reorder & Upstream Reference Validation ----------

test('validateFlowSpec passes on valid DAG and flags broken upstream refs immediately after reorder', () => {
  const blocks = sampleBlocks();
  const spec = sampleSpec();

  assert.deepEqual(validateFlowSpec(spec, blocks), []);

  // Move `review` (index 1) ABOVE `diff` (index 0) -> `review` references `steps.diff.output.diff`!
  const reordered = {
    ...spec,
    steps: reorderTopLevelSteps(spec.steps, 1, 0),
  };
  assert.deepEqual(
    reordered.steps.map((s) => s.id),
    ['review', 'diff', 'risk_gate'],
  );

  const issues = validateFlowSpec(reordered, blocks);
  assert.equal(issues.length, 1);
  assert.equal(issues[0].step_id, 'review');
  assert.equal(issues[0].field, 'diff');
  assert.equal(issues[0].severity, 'error');
  assert.match(issues[0].message, /runs downstream/);

  // Reordering back fixes the issue cleanly
  const restored = {
    ...reordered,
    steps: reorderTopLevelSteps(reordered.steps, 0, 1),
  };
  assert.deepEqual(validateFlowSpec(restored, blocks), []);
});

test('validateFlowSpec catches duplicate step IDs, unknown blocks, and cross-branch references', () => {
  const blocks = sampleBlocks();
  const spec = sampleSpec();
  // Inject a cross-branch reference from `else` (`notify_ok`) to sibling `then` (`post_changes`)
  spec.steps[2].branches.else[0].with.body = 'See review {{steps.post_changes.output.review_id}}';
  // Inject duplicate step ID and unknown block
  spec.steps.push({
    id: 'diff',
    name: 'Duplicate & Unknown',
    use: 'custom.missing_block',
    with: { x: '{{steps.ghost_step.output.val}}' },
  });

  const issues = validateFlowSpec(spec, blocks);
  assert.ok(issues.some((i) => i.step_id === 'notify_ok' && i.severity === 'error'));
  assert.ok(issues.some((i) => i.step_id === 'diff' && /Duplicate step ID/.test(i.message)));
  assert.ok(issues.some((i) => i.step_id === 'diff' && i.severity === 'warning' && /Unknown action block/.test(i.message)));
  assert.ok(issues.some((i) => i.step_id === 'diff' && /does not exist/.test(i.message)));
});

test('reorderTopLevelSteps does not mutate input array and ignores out-of-bounds indices', () => {
  const steps = sampleSpec().steps;
  const origIds = steps.map((s) => s.id);
  const moved = reorderTopLevelSteps(steps, 0, 2);
  assert.deepEqual(steps.map((s) => s.id), origIds);
  assert.deepEqual(moved.map((s) => s.id), ['review', 'risk_gate', 'diff']);

  assert.deepEqual(reorderTopLevelSteps(steps, -1, 1).map((s) => s.id), origIds);
  assert.deepEqual(reorderTopLevelSteps(steps, 0, 99).map((s) => s.id), origIds);
});

// ---------- 3. Graph Topology Builder & Nested Control-Flow Lanes ----------

test('getStepLanes, flattenFlowSteps, and findFlowStep support all control-flow lane types', () => {
  const complexSpec = {
    id: 'complex',
    name: 'Complex Lanes',
    description: '',
    enabled: true,
    source: 'user',
    trigger: { use: 'manual.run', with: {} },
    steps: [
      {
        id: 'sw',
        name: 'Switch Env',
        use: 'logic.switch',
        with: { expression: 'trigger.env' },
        cases: {
          prod: [{ id: 's_prod', name: 'Prod Step', use: 'bridge.thread_post', with: {} }],
        },
        default: [{ id: 's_def', name: 'Default Step', use: 'bridge.thread_post', with: {} }],
      },
      {
        id: 'loop',
        name: 'For Each File',
        use: 'logic.for_each',
        with: { items: '{{trigger.files}}' },
        body: [{ id: 's_item', name: 'Check Item', use: 'git.diff_summary', with: {} }],
      },
      {
        id: 'guard',
        name: 'Try Catch',
        use: 'logic.try_catch',
        with: {},
        try: [{ id: 's_try', name: 'Try Work', use: 'git.diff_summary', with: {} }],
        catch: [{ id: 's_catch', name: 'Compensate', use: 'bridge.thread_post', with: {} }],
        finally: [{ id: 's_fin', name: 'Cleanup', use: 'bridge.thread_post', with: {} }],
      },
    ],
  };

  assert.deepEqual(
    getStepLanes(complexSpec.steps[0]).map((l) => l.key),
    ['prod', 'default'],
  );
  assert.deepEqual(
    getStepLanes(complexSpec.steps[1]).map((l) => l.key),
    ['body'],
  );
  assert.deepEqual(
    getStepLanes(complexSpec.steps[2]).map((l) => l.key),
    ['try', 'catch', 'finally'],
  );

  const flat = flattenFlowSteps(complexSpec.steps);
  assert.equal(flat.length, 9);
  const found = findFlowStep(complexSpec, 's_catch');
  assert.equal(found?.parentStepId, 'guard');
  assert.equal(found?.laneKey, 'catch');
});

test('buildFlowGraphLayout produces non-overlapping coordinates and formatted typed edge labels', () => {
  const blocks = sampleBlocks();
  const spec = sampleSpec();
  const layout = buildFlowGraphLayout(spec, blocks, { compact: false });

  // Trigger + 3 top-level steps + 2 branch child steps = 6 nodes
  assert.equal(layout.nodes.length, 6);
  assert.equal(layout.nodes[0].id, '__trigger__');
  assert.equal(layout.nodes[0].is_trigger, true);

  // Verify no two nodes overlap in 2D bounding boxes
  for (let i = 0; i < layout.nodes.length; i += 1) {
    for (let j = i + 1; j < layout.nodes.length; j += 1) {
      const a = layout.nodes[i];
      const b = layout.nodes[j];
      const overlapX = a.x < b.x + b.width && a.x + a.width > b.x;
      const overlapY = a.y < b.y + b.height && a.y + a.height > b.y;
      assert.equal(overlapX && overlapY, false, `Nodes ${a.id} and ${b.id} overlap`);
    }
  }

  // Verify directed edges include trigger -> diff, diff -> review, review -> risk_gate, risk_gate -> then/else
  assert.ok(layout.edges.some((e) => e.from === '__trigger__' && e.to === 'diff' && e.label === 'PullRequest'));
  assert.ok(layout.edges.some((e) => e.from === 'diff' && e.to === 'review' && e.label === 'DiffSummary'));
  assert.ok(layout.edges.some((e) => e.from === 'risk_gate' && e.to === 'post_changes' && e.label === 'THEN'));
  assert.ok(layout.edges.some((e) => e.from === 'risk_gate' && e.to === 'notify_ok' && e.label === 'ELSE'));

  // Long enum edge labels compress cleanly
  assert.equal(formatGraphEdgeLabel('enum<approved|changes_requested|commented>'), 'enum(3)');
  assert.equal(formatGraphEdgeLabel('VeryLongCustomDomainTypeName'), 'VeryLongCustomD…');
});

// ---------- 4. Built-in vs User Filter Logic & Needs-You Counts ----------

test('filterFlowsByTab filters All | My Flows | Built-ins and matches search across metadata', () => {
  const flows = [
    {
      id: 'pr-guardian',
      project_slug: 'bridge',
      name: 'PR Guardian',
      description: 'Cross-model review gate',
      source: 'builtin',
      enabled: true,
      trigger_kind: 'github.pr_event',
      tags: ['reviews', 'security'],
      toolchain: 'rust',
      spec: sampleSpec(),
    },
    {
      id: 'cleanup-worktrees',
      project_slug: 'bridge',
      name: 'Auto-Clean Stale Worktrees',
      description: 'Prunes merged worktrees',
      source: 'builtin',
      enabled: true,
      trigger_kind: 'schedule.cron',
      tags: ['maintenance'],
      toolchain: null,
      spec: sampleSpec(),
    },
    {
      id: 'my-slack-bot',
      project_slug: 'bridge',
      name: 'Slack Release Bot',
      description: 'Posts weekday changelog',
      source: 'user',
      enabled: true,
      trigger_kind: 'schedule.cron',
      tags: ['slack', 'releases'],
      toolchain: null,
      spec: sampleSpec(),
    },
    {
      id: 'legacy-auto-verify',
      project_slug: 'bridge',
      name: 'Legacy Verify Rule',
      description: 'Projected autopilot rule',
      source: 'legacy_autopilot',
      enabled: false,
      trigger_kind: 'github.pr_event',
      tags: ['ci'],
      toolchain: 'node',
      spec: sampleSpec(),
    },
  ];

  assert.equal(filterFlowsByTab(flows, 'all').length, 4);
  assert.deepEqual(
    filterFlowsByTab(flows, 'builtin').map((f) => f.id),
    ['pr-guardian', 'cleanup-worktrees', 'legacy-auto-verify'],
  );
  assert.deepEqual(
    filterFlowsByTab(flows, 'user').map((f) => f.id),
    ['my-slack-bot'],
  );
  // Strictly empty "My Flows" when only built-ins and legacy autopilots exist
  const onlyBuiltins = flows.filter((f) => f.source !== 'user');
  assert.deepEqual(filterFlowsByTab(onlyBuiltins, 'user'), []);
  assert.deepEqual(
    filterFlowsByTab(flows, 'all', 'rust').map((f) => f.id),
    ['pr-guardian'],
  );
  assert.deepEqual(
    filterFlowsByTab(flows, 'user', 'slack').map((f) => f.id),
    ['my-slack-bot'],
  );
});

test('countNeedsYouFlows counts only live failed and waiting_approval runs for the active project', () => {
  const runs = [
    { id: 'r1', flow_id: 'f1', project_slug: 'bridge', status: 'failed', is_dry_run: false, mutation_plan: [], started_at: '', duration_ms: 100, total_tokens: 0, cost_usd: 0 },
    { id: 'r2', flow_id: 'f1', project_slug: 'bridge', status: 'waiting_approval', is_dry_run: false, mutation_plan: [], started_at: '', duration_ms: 100, total_tokens: 0, cost_usd: 0 },
    { id: 'r3', flow_id: 'f1', project_slug: 'bridge', status: 'failed', is_dry_run: true, mutation_plan: [], started_at: '', duration_ms: 100, total_tokens: 0, cost_usd: 0 },
    { id: 'r4', flow_id: 'f1', project_slug: 'bridge', status: 'succeeded', is_dry_run: false, mutation_plan: [], started_at: '', duration_ms: 100, total_tokens: 0, cost_usd: 0 },
    { id: 'r5', flow_id: 'f1', project_slug: 'other', status: 'failed', is_dry_run: false, mutation_plan: [], started_at: '', duration_ms: 100, total_tokens: 0, cost_usd: 0 },
  ];

  assert.equal(countNeedsYouFlows(runs, 'bridge'), 2);
  assert.equal(countNeedsYouFlows(runs, 'other'), 1);
  assert.equal(countNeedsYouFlows(runs), 3);
});

// ---------- 5. Schema-Driven Metadata, Runtime Derivation & YAML Serialization ----------

test('deriveFlowRuntime classifies deterministic, hybrid, and agentic workflows accurately', () => {
  const blocks = sampleBlocks();
  const spec = sampleSpec();
  assert.equal(deriveFlowRuntime(spec, blocks), 'hybrid');

  const detOnly = {
    ...spec,
    steps: [spec.steps[0]],
  };
  assert.equal(deriveFlowRuntime(detOnly, blocks), 'deterministic');
});

test('serializeFlowSpecToYaml and generateBlockYamlMarkdown emit canonical YAML+MD contracts', () => {
  const spec = sampleSpec();
  const yaml = serializeFlowSpecToYaml(spec, 'bridge');
  assert.match(yaml, /^schema: bridge-flow\/v1/m);
  assert.match(yaml, /^project_slug: bridge/m);
  assert.match(yaml, /^source: builtin/m);
  assert.match(yaml, /use: github\.pr_event/);
  assert.match(yaml, /branches:/);
  assert.match(yaml, /then:/);
  assert.match(yaml, /else:/);

  const blocks = sampleBlocks();
  const reviewBlock = blocks.get('agent.review_diff');
  const md = generateBlockYamlMarkdown(reviewBlock);
  assert.match(md, /^---/m);
  assert.match(md, /schema: bridge-flow-action\/v1/);
  assert.match(md, /id: agent\.review_diff/);
  assert.match(md, /## Purpose/);
  assert.match(md, /## Deterministic Binding/);
  assert.match(md, /## Execution Prompt/);
  assert.match(md, /## Dry-Run Behavior/);
  assert.match(md, /## Error Handling/);
  assert.match(md, /## Examples/);
});

test('schema-driven UI metadata maps and formatDurationMs cover all canonical enums', () => {
  for (const cat of ['core', 'logic', 'github', 'dev', 'bridge', 'agent', 'custom']) {
    assert.ok(FLOW_CATEGORY_META[cat].label);
    assert.ok(FLOW_CATEGORY_META[cat].dark.startsWith('#'));
    assert.ok(FLOW_CATEGORY_META[cat].light.startsWith('#'));
  }
  for (const rt of ['deterministic', 'hybrid', 'agentic']) {
    assert.ok(FLOW_RUNTIME_META[rt].short);
  }
  for (const se of ['none', 'read_only', 'workspace_write', 'bridge_write', 'external_write', 'human_gate']) {
    assert.ok(FLOW_SIDE_EFFECT_META[se].label);
  }
  for (const st of ['queued', 'running', 'waiting_approval', 'waiting_event', 'succeeded', 'failed', 'skipped', 'cancelled', 'simulated']) {
    assert.ok(FLOW_STATE_META[st].label);
  }

  assert.equal(formatDurationMs(0), '0ms');
  assert.equal(formatDurationMs(420), '420ms');
  assert.equal(formatDurationMs(2350), '2.4s');
});

// ---------- 6. v1 Polish: Drag Target Index, Budget Summary & Last Real Event ----------

test('computeDragTargetIndex computes accurate slot targets across uniform and variable-height cards', () => {
  // Edge cases
  assert.equal(computeDragTargetIndex(0, 120, []), 0);
  assert.equal(computeDragTargetIndex(0, 120, [100]), 0);
  assert.equal(computeDragTargetIndex(1, 0, [100, 100, 100], 12), 1);

  // Uniform 100px cards with 12px gap:
  // Slot 0: [0, 100] center 50; Slot 1: [112, 212] center 162; Slot 2: [224, 324] center 274
  const uniform = [100, 100, 100];
  assert.equal(computeDragTargetIndex(0, 50, uniform, 12), 0); // bottom=150 < 162
  assert.equal(computeDragTargetIndex(0, 70, uniform, 12), 1); // bottom=170 > 162
  assert.equal(computeDragTargetIndex(0, 190, uniform, 12), 2); // bottom=290 > 274
  assert.equal(computeDragTargetIndex(0, 999, uniform, 12), 2); // clamps to last index

  // Moving upward from index 2:
  // top = 224 + translationY
  assert.equal(computeDragTargetIndex(2, -40, uniform, 12), 2); // top=184 > 162
  assert.equal(computeDragTargetIndex(2, -70, uniform, 12), 1); // top=154 < 162
  assert.equal(computeDragTargetIndex(2, -190, uniform, 12), 0); // top=34 < 50
  assert.equal(computeDragTargetIndex(2, -999, uniform, 12), 0); // clamps to 0

  // Variable heights (short 80px card crossing a tall 240px expanded branch card):
  // Slot 0: [0, 80] center 40; Slot 1: [90, 330] center 210; Slot 2: [340, 420] center 380
  const variable = [80, 240, 80];
  assert.equal(computeDragTargetIndex(0, 120, variable, 10), 0); // bottom=200 < 210 (no premature flip)
  assert.equal(computeDragTargetIndex(0, 140, variable, 10), 1); // bottom=220 > 210
  assert.equal(computeDragTargetIndex(2, -120, variable, 10), 2); // top=220 > 210
  assert.equal(computeDragTargetIndex(2, -140, variable, 10), 1); // top=200 < 210
});

test('formatFlowBudgetSummary & formatFlowDurationSeconds compute healthy, warning, exceeded, and cooldown states', () => {
  assert.equal(formatFlowDurationSeconds(0), '0s');
  assert.equal(formatFlowDurationSeconds(45), '45s');
  assert.equal(formatFlowDurationSeconds(90), '1m 30s');
  assert.equal(formatFlowDurationSeconds(3600), '1h');
  assert.equal(formatFlowDurationSeconds(3900), '1h 5m');

  // No limits configured
  const unlimited = formatFlowBudgetSummary(null, null);
  assert.equal(unlimited.hasLimits, false);
  assert.equal(unlimited.status, 'ok');
  assert.equal(unlimited.tone, 'neutral');
  assert.equal(unlimited.compactLabel, 'No limits');

  // Healthy budget (<80%)
  const healthy = formatFlowBudgetSummary(
    { max_runs_per_day: 20, max_daily_cost_usd: 5, cooldown_secs: 60 },
    { runs_today: 5, cost_today_usd: 1.25, cooldown_remaining_secs: 0, budget_status: 'ok' },
  );
  assert.equal(healthy.hasLimits, true);
  assert.equal(healthy.status, 'ok');
  assert.equal(healthy.tone, 'success');
  assert.equal(healthy.runsLabel, '5/20 runs');
  assert.equal(healthy.costLabel, '$1.25/$5.00');
  assert.equal(healthy.isCoolingDown, false);

  // Warning threshold (>=80%)
  const warning = formatFlowBudgetSummary(
    { max_runs_per_day: 10, max_daily_cost_usd: 4 },
    { runs_today: 8, cost_today_usd: 1.0, cooldown_remaining_secs: 0, budget_status: 'ok' },
  );
  assert.equal(warning.status, 'warning');
  assert.equal(warning.tone, 'warning');

  // Exceeded cap (>=100% cost)
  const exceeded = formatFlowBudgetSummary(
    { max_runs_per_day: 10, max_daily_cost_usd: 2.5 },
    { runs_today: 4, cost_today_usd: 2.5, cooldown_remaining_secs: 0, budget_status: 'ok' },
  );
  assert.equal(exceeded.status, 'exceeded');
  assert.equal(exceeded.tone, 'danger');
  assert.match(exceeded.compactLabel, /Budget cap/);

  // Cooldown active overrides healthy tone to warning
  const cooling = formatFlowBudgetSummary(
    { max_runs_per_day: 20, cooldown_secs: 120 },
    { runs_today: 2, cost_today_usd: 0, cooldown_remaining_secs: 75, budget_status: 'ok' },
  );
  assert.equal(cooling.isCoolingDown, true);
  assert.equal(cooling.tone, 'warning');
  assert.equal(cooling.cooldownLabel, 'Cooldown 1m 15s');
});

test('formatLastEventSummary formats PR, branch, channel, and fallback trigger events cleanly', () => {
  assert.equal(formatLastEventSummary(null), null);
  assert.equal(
    formatLastEventSummary({
      run_id: 'frun-42',
      flow_id: 'pr-guardian',
      trigger_id: 'github.pr_event',
      fired_at: '2027-01-01T10:00:00Z',
      payload: { pr: { number: 142 } },
    }),
    'PR #142 · frun-42',
  );
  assert.equal(
    formatLastEventSummary({
      run_id: 'frun-43',
      flow_id: 'branch-check',
      trigger_id: 'git.branch_push',
      fired_at: '2027-01-01T10:05:00Z',
      payload: { branch: 'feat/flows-v1' },
    }),
    'feat/flows-v1 · frun-43',
  );
  assert.equal(
    formatLastEventSummary({
      run_id: 'frun-44',
      flow_id: 'mention-bot',
      trigger_id: 'bridge.thread_mention',
      fired_at: '2027-01-01T10:10:00Z',
      payload: { channel: '#reviews' },
    }),
    '#reviews · frun-44',
  );
  assert.equal(
    formatLastEventSummary({
      run_id: 'frun-45',
      flow_id: 'cron-job',
      trigger_id: 'schedule.cron',
      fired_at: '2027-01-01T10:15:00Z',
      payload: {},
    }),
    'schedule.cron · frun-45',
  );
});

test('serializeFlowSpecToYaml emits budget and cooldown limits when present', () => {
  const spec = {
    ...sampleSpec(),
    limits: {
      max_runs_per_day: 25,
      max_daily_cost_usd: 4.5,
      cooldown_secs: 120,
      on_budget_exceeded: 'pause',
    },
  };
  const yaml = serializeFlowSpecToYaml(spec, 'bridge');
  assert.match(yaml, /^limits:/m);
  assert.match(yaml, /max_runs_per_day: 25/);
  assert.match(yaml, /max_daily_cost_usd: 4\.5/);
  assert.match(yaml, /cooldown_secs: 120/);
  assert.match(yaml, /on_budget_exceeded: "?pause"?/);
});

// ---------- 7. Resizable Mobile Copilot Drawer Math & Systemic Tab-Bar Clearance ----------

test('computeTabBarBottomInset guarantees systemic bottom clearance across iOS, Android, Mobile Web, and Desktop', () => {
  // Desktop left rail needs 0 bottom tab clearance on every platform
  assert.equal(computeTabBarBottomInset('web', 0, true), 0);
  assert.equal(computeTabBarBottomInset('ios', 34, true), 0);
  // iOS NativeTabs floating Liquid Glass pill (iPhone 17 Pro safeAreaBottom = 34 -> 118pt; 0 -> 104pt)
  assert.equal(computeTabBarBottomInset('ios', 34, false), 118);
  assert.equal(computeTabBarBottomInset('ios', 0, false), 104);
  assert.equal(computeTabBarBottomInset('ios', -5, false), 104);
  // Android native bottom tabs
  assert.equal(computeTabBarBottomInset('android', 24, false), 100);
  assert.equal(computeTabBarBottomInset('android', 0, false), 76);
  // Mobile Web flex sibling bottom tab bar
  assert.equal(computeTabBarBottomInset('web', 0, false), 24);
  assert.equal(computeTabBarBottomInset('web', 34, false), 24);
});

test('computeCopilotTabBarClearance clears iOS Liquid Glass pill while staying 0 on Web', () => {
  // iPhone 17 Pro (`insets.bottom = 34pt`, glass pill top rim at ~83-84pt -> 88pt clearance)
  assert.equal(computeCopilotTabBarClearance('ios', 34), 88);
  // Smaller/zero inset iOS still guarantees >= 88pt minimum clearance
  assert.equal(computeCopilotTabBarClearance('ios', 0), 88);
  assert.equal(computeCopilotTabBarClearance('ios', 44), 98);
  // Android respects gesture nav inset with 12pt minimum
  assert.equal(computeCopilotTabBarClearance('android', 24), 24);
  assert.equal(computeCopilotTabBarClearance('android', 0), 12);
  // Mobile Web renders bottom tab bar as a non-overlapping flex sibling
  assert.equal(computeCopilotTabBarClearance('web', 34), 0);
  assert.equal(computeCopilotTabBarClearance('web', 0), 0);
});

test('computeCopilotDrawerBounds and clampCopilotDrawerHeight enforce strict vertical invariants', () => {
  // iPhone 17 Pro portrait inside TabScreenFrame (~760pt height, 88pt clearance, 64pt header)
  const iosBounds = computeCopilotDrawerBounds(760, 88, 64);
  assert.equal(iosBounds.collapsedHeight, 152);
  assert.ok(iosBounds.collapsedHeight < iosBounds.minOpenHeight);
  assert.ok(iosBounds.minOpenHeight <= iosBounds.halfHeight);
  assert.ok(iosBounds.halfHeight < iosBounds.maxHeight);
  assert.ok(iosBounds.maxHeight <= 760);

  // Mobile Web 390x844 (~720px content height, 0 clearance, 64px header)
  const webBounds = computeCopilotDrawerBounds(720, 0, 64);
  assert.equal(webBounds.collapsedHeight, 64);
  assert.ok(webBounds.halfHeight >= 300 && webBounds.halfHeight <= 420);

  // Height clamping
  assert.equal(clampCopilotDrawerHeight(20, iosBounds), iosBounds.collapsedHeight);
  assert.equal(clampCopilotDrawerHeight(9999, iosBounds), iosBounds.maxHeight);
  assert.equal(clampCopilotDrawerHeight(Number.NaN, iosBounds), iosBounds.collapsedHeight);
  assert.equal(clampCopilotDrawerHeight(420.6, iosBounds), 421);
});

test('resolveCopilotDrawerSnap handles velocity flicks, magnetic detents, and free custom resize', () => {
  const bounds = computeCopilotDrawerBounds(760, 88, 64);

  // Fast flick UP from collapsed -> half; very strong flick UP -> expanded
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.collapsedHeight + 30, -700, bounds),
    { detent: 'half', height: bounds.halfHeight },
  );
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.collapsedHeight + 30, -1600, bounds),
    { detent: 'expanded', height: bounds.maxHeight },
  );
  // Fast flick UP from half -> expanded
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.halfHeight, -700, bounds),
    { detent: 'expanded', height: bounds.maxHeight },
  );

  // Fast flick DOWN from expanded -> half; very strong flick DOWN -> collapsed
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.maxHeight, 700, bounds),
    { detent: 'half', height: bounds.halfHeight },
  );
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.maxHeight, 1600, bounds),
    { detent: 'collapsed', height: bounds.collapsedHeight },
  );
  // Fast flick DOWN from half -> collapsed
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.halfHeight, 700, bounds),
    { detent: 'collapsed', height: bounds.collapsedHeight },
  );

  // Gentle drag near bottom collapses cleanly
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.collapsedHeight + 25, 0, bounds),
    { detent: 'collapsed', height: bounds.collapsedHeight },
  );

  // Gentle drag within 28pt magnetic zone snaps cleanly to half / expanded
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.halfHeight + 15, 0, bounds),
    { detent: 'half', height: bounds.halfHeight },
  );
  assert.deepEqual(
    resolveCopilotDrawerSnap(bounds.maxHeight - 15, 0, bounds),
    { detent: 'expanded', height: bounds.maxHeight },
  );

  // Gentle drag to custom mid-open height preserves exact resized height (free resize!)
  const customH = Math.round((bounds.halfHeight + bounds.maxHeight) / 2) + 10;
  const customSnap = resolveCopilotDrawerSnap(customH, 0, bounds);
  assert.equal(customSnap.height, customH);
  assert.equal(customSnap.detent, 'expanded');
});

// ---------- 8. Wave 1: Voice-to-Flow Dictation Merge & Nested Sub-Flow Graph ----------

test('mergeDictationTranscript cleanly combines typed Flow Copilot prompts with dictated speech', () => {
  const fresh = mergeDictationTranscript('', 'When a PR opens', 'run cargo test');
  assert.equal(fresh.displayText, 'When a PR opens run cargo test');
  assert.equal(fresh.committedText, 'When a PR opens');
  assert.equal(fresh.hasDictatedContent, true);

  const appended = mergeDictationTranscript(
    'Review every PR',
    'and post findings to #reviews.',
    '',
  );
  assert.equal(appended.committedText, 'Review every PR and post findings to #reviews.');

  // Punctuation attaches cleanly without inserting an unwanted space
  const punct = mergeDictationTranscript('Run tests', ', then notify', '');
  assert.equal(punct.committedText, 'Run tests, then notify');
});

test('nested logic.call_flow sub-flow steps validate, serialize to YAML, and build clean graph nodes', () => {
  const blocks = sampleBlocks();
  blocks.set('logic.call_flow', {
    id: 'logic.call_flow',
    version: '1.0.0',
    kind: 'action',
    name: 'Call Sub-Flow',
    description: 'Invokes another Flow in this project and returns its outputs.',
    category: 'logic',
    icon: 'layers',
    color: '#94a3b8',
    runtime: 'deterministic',
    handler: 'builtin://logic/call_flow',
    side_effects: 'none',
    dry_run: { mode: 'execute_readonly', summary_template: 'Invoke sub-flow' },
    inputs: {
      flow_id: { type: 'string', required: true },
      inputs: { type: 'json' },
    },
    outputs: {
      child_run_id: { type: 'string' },
      status: { type: 'string' },
    },
  });

  const parentSpec = {
    schema: 'bridge-flow/v1',
    id: 'release-pipeline',
    version: '1.0.0',
    name: 'Release Pipeline',
    description: 'Calls PR Guardian as a sub-flow.',
    enabled: true,
    source: 'user',
    trigger: { use: 'github.pr_event', with: { events: ['opened'] } },
    steps: [
      {
        id: 'call_guardian',
        name: 'Run PR Guardian',
        use: 'logic.call_flow',
        with: {
          flow_id: 'pr-guardian',
          inputs: { pr: '{{trigger.pr.number}}' },
        },
      },
      {
        id: 'announce',
        name: 'Announce Result',
        use: 'bridge.thread_post',
        with: {
          channel: 'releases',
          body: 'Sub-flow {{steps.call_guardian.output.child_run_id}} finished',
        },
      },
    ],
  };

  assert.deepEqual(validateFlowSpec(parentSpec, blocks), []);
  const layout = buildFlowGraphLayout(parentSpec, blocks, { compact: true });
  assert.equal(layout.nodes.length, 3);
  assert.ok(layout.nodes.some((n) => n.id === 'call_guardian' && n.block_id === 'logic.call_flow'));
  assert.ok(layout.edges.some((e) => e.from === 'call_guardian' && e.to === 'announce'));

  const yaml = serializeFlowSpecToYaml(parentSpec, 'bridge');
  assert.match(yaml, /use: logic\.call_flow/);
  assert.match(yaml, /flow_id: "pr-guardian"/);
});
