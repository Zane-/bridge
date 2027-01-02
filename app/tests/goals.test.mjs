// Run from app/: node --test tests/goals.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildAutonomyPresetPatch,
  collectGoalProofItems,
  computeGoalChecklistProgress,
  computeGoalWorkSummary,
  countOpenBlockers,
  defaultCrewStrategySyncConfig,
  describeGoalMissionState,
  formatAgentTurnBreakdown,
  formatExperimentDelta,
  formatGoalActiveWorkSummary,
  formatMeetingSchedule,
  goalAutonomyLevelLabel,
  goalCrewRoleLabel,
  groupGoalWorkByMilestone,
  nextGoalCrewRole,
  normalizeGoalAutonomy,
  parseGoalDailyTurnBudget,
  parseGoalFlatCheckins,
  resolveGoalActiveWork,
  resolveGoalRunTargetLabel,
  resolveGoalTurnBurn,
  splitGoalWorkItems,
} from '../src/lib/goals.ts';

function makeItem(overrides = {}) {
  return {
    id: 'item-1',
    project_slug: 'studio',
    title: 'Implement pigment blending',
    kind: 'task',
    status: 'in_progress',
    priority: 'P1',
    description: '',
    author_id: 'dev-a',
    created_at: '2027-01-01T00:00:00Z',
    updated_at: '2027-01-01T01:00:00Z',
    ...overrides,
  };
}

function makeMilestone(overrides = {}) {
  return {
    id: 'ms-1',
    project_slug: 'studio',
    title: 'Core Engine Pass',
    description: 'First performance wave',
    status: 'active',
    sort_order: 0,
    auto_drive: true,
    created_by: 'op',
    created_at: '2027-01-01T00:00:00Z',
    updated_at: '2027-01-01T01:00:00Z',
    counts: { total: 2, ready: 1, in_progress: 0, in_review: 0, blocked: 1, merged: 0 },
    ...overrides,
  };
}

function makeRun(overrides = {}) {
  return {
    id: 'run-1',
    agent_id: 'dev-a',
    project_slug: 'studio',
    scope_key: 'item:item-1',
    trigger_seq: 1,
    trigger_author_id: 'operator',
    state: 'running',
    started_at: '2027-01-01T01:05:00Z',
    reply_channel: 'item:item-1',
    permission_profile: 'worktree_edit',
    runtime: 'claude',
    streams_events: true,
    event_count: 3,
    ...overrides,
  };
}

test('parseGoalDailyTurnBudget and parseGoalFlatCheckins enforce exact integer bounds', () => {
  assert.equal(parseGoalDailyTurnBudget('1'), 1);
  assert.equal(parseGoalDailyTurnBudget(' 25 '), 25);
  assert.equal(parseGoalDailyTurnBudget('500'), 500);
  assert.equal(parseGoalDailyTurnBudget('0'), null);
  assert.equal(parseGoalDailyTurnBudget('501'), null);
  assert.equal(parseGoalDailyTurnBudget('12.5'), null);
  assert.equal(parseGoalDailyTurnBudget('abc'), null);

  assert.equal(parseGoalFlatCheckins('1'), 1);
  assert.equal(parseGoalFlatCheckins('50'), 50);
  assert.equal(parseGoalFlatCheckins('0'), null);
  assert.equal(parseGoalFlatCheckins('51'), null);
});

test('normalizeGoalAutonomy and buildAutonomyPresetPatch handle legacy and expanded payloads', () => {
  assert.deepEqual(normalizeGoalAutonomy(undefined), {
    autonomy_level: 'advise',
    agent_edits: false,
    auto_drive: false,
    auto_merge: false,
    auto_resume_daily: false,
    max_concurrent_tasks: 2,
    crew: [],
  });

  // Legacy hub payload with only agent_edits/auto_merge
  const legacyPlan = normalizeGoalAutonomy({ agent_edits: true, auto_merge: false });
  assert.equal(legacyPlan.autonomy_level, 'plan_and_build');
  assert.equal(legacyPlan.max_concurrent_tasks, 2);

  const legacyFull = normalizeGoalAutonomy({ agent_edits: true, auto_merge: true });
  assert.equal(legacyFull.autonomy_level, 'full_auto');

  // Clamps out-of-range max_concurrent_tasks
  const clamped = normalizeGoalAutonomy({
    autonomy_level: 'plan_and_build',
    agent_edits: true,
    auto_drive: true,
    auto_merge: false,
    auto_resume_daily: true,
    max_concurrent_tasks: 99,
    crew: [{ agent_id: 'dev-a', role: 'lead' }],
  });
  assert.equal(clamped.max_concurrent_tasks, 8);
  assert.equal(clamped.crew.length, 1);

  assert.deepEqual(buildAutonomyPresetPatch('plan_and_build'), {
    autonomy_level: 'plan_and_build',
    agent_edits: true,
    auto_drive: true,
    auto_merge: false,
    auto_resume_daily: true,
    max_concurrent_tasks: 2,
  });
  assert.equal(buildAutonomyPresetPatch('full_auto').auto_merge, true);
  assert.equal(buildAutonomyPresetPatch('advise').agent_edits, false);
  assert.equal(goalAutonomyLevelLabel('plan_and_build'), 'Plan & Build');
});

test('crew role cycling and meeting schedule formatting are deterministic', () => {
  assert.equal(nextGoalCrewRole('lead'), 'builder');
  assert.equal(nextGoalCrewRole('builder'), 'critic');
  assert.equal(nextGoalCrewRole('critic'), 'researcher');
  assert.equal(nextGoalCrewRole('researcher'), 'general');
  assert.equal(nextGoalCrewRole('general'), 'lead');
  assert.equal(goalCrewRoleLabel('researcher'), 'Researcher');

  assert.equal(formatMeetingSchedule({ schedule_kind: 'interval', interval_mins: 120 }), 'Every 2h');
  assert.equal(formatMeetingSchedule({ schedule_kind: 'interval', interval_mins: 360 }), 'Every 6h');
  assert.equal(formatMeetingSchedule({ schedule_kind: 'interval', interval_mins: 1440 }), 'Daily');
  assert.equal(formatMeetingSchedule({ schedule_kind: 'interval', interval_mins: 90 }), 'Every 90m');
  assert.equal(formatMeetingSchedule({ schedule_kind: 'on_queue_empty', interval_mins: null }), 'When queue empties');
  assert.equal(formatMeetingSchedule({ schedule_kind: 'on_merge', interval_mins: null }), 'On PR merge');
  assert.equal(formatMeetingSchedule({ schedule_kind: 'manual', interval_mins: null }), 'Manual only');

  const syncDefault = defaultCrewStrategySyncConfig();
  assert.equal(syncDefault.title, 'Crew Strategy Sync');
  assert.equal(syncDefault.post_mode, 'linked_thread_with_recap');
});

test('describeGoalMissionState prioritizes active meeting, budget sleep, sign-offs, and auto-drive', () => {
  const emptyWork = { liveRuns: [], activeItems: [], readyItems: [], blockedItems: [] };
  const activeGoal = {
    status: 'active',
    paused_reason: null,
    checkin_cadence: 'every_6h',
    autonomy: {
      autonomy_level: 'plan_and_build',
      agent_edits: true,
      auto_drive: true,
      auto_merge: false,
      auto_resume_daily: true,
      max_concurrent_tasks: 2,
      crew: [],
    },
  };

  // Active discussing meeting wins top priority
  const discussing = describeGoalMissionState({
    goal: activeGoal,
    activeWork: emptyWork,
    activeMeeting: {
      status: 'discussing',
      current_round: 2,
      discussion_rounds: 2,
      turns_taken: 3,
      max_turns: 8,
      title: 'Crew Strategy Sync',
    },
    pendingSubmissionsCount: 1,
  });
  assert.equal(discussing.label, 'Meeting in progress · Round 2/2');

  // Budget sleeping with daily auto-resume
  const sleeping = describeGoalMissionState({
    goal: { ...activeGoal, status: 'paused', paused_reason: 'budget_exhausted' },
    activeWork: emptyWork,
  });
  assert.equal(sleeping.label, 'Budget sleeping · resumes UTC 00:00');
  assert.equal(sleeping.tone, 'warning');

  // Step sign-off pending
  const signoff = describeGoalMissionState({
    goal: activeGoal,
    activeWork: emptyWork,
    pendingSubmissionsCount: 2,
  });
  assert.equal(signoff.label, '2 steps awaiting your sign-off');

  // Auto-driving active tasks
  const driving = describeGoalMissionState({
    goal: activeGoal,
    activeWork: {
      ...emptyWork,
      activeItems: [makeItem({ id: 'a1' }), makeItem({ id: 'a2' })],
    },
  });
  assert.equal(driving.label, 'Auto-driving · 2 active tasks');
  assert.equal(driving.tone, 'success');
});

test('resolveGoalActiveWork and computeGoalWorkSummary cover linked items, milestone items, subtasks, and meeting threads', () => {
  const goal = {
    project_slug: 'studio',
    thread_id: 'thr-goal',
    links: [
      {
        goal_id: 'g1',
        target_kind: 'item',
        target_id: 'item-parent',
        checklist_item_id: 'step-1',
        created_by: 'op',
        created_at: '',
      },
      { goal_id: 'g1', target_kind: 'milestone', target_id: 'ms-1', created_by: 'op', created_at: '' },
      { goal_id: 'g1', target_kind: 'thread', target_id: 'thr-extra', created_by: 'op', created_at: '' },
    ],
  };
  const items = [
    makeItem({ id: 'item-parent', status: 'in_progress', title: 'Brush kernel' }),
    makeItem({ id: 'item-child', parent_id: 'item-parent', status: 'in_review', pr_number: 42, title: 'Pigment shader' }),
    makeItem({ id: 'item-ms', milestone_id: 'ms-1', status: 'ready', title: 'Wet drying pass' }),
    makeItem({ id: 'item-blocked', milestone_id: 'ms-1', status: 'blocked', title: 'Waiting on asset' }),
    makeItem({ id: 'item-merged', milestone_id: 'ms-1', status: 'merged', title: 'Initial benchmark harness' }),
    makeItem({ id: 'item-other', status: 'in_progress', title: 'Unrelated task' }),
  ];
  const milestones = [makeMilestone({ id: 'ms-1' }), makeMilestone({ id: 'ms-other', title: 'Other' })];
  const meetings = [{ title: 'Crew Strategy Sync', transcript_thread_id: 'thr-meeting-1' }];
  const runs = [
    makeRun({ id: 'run-thread', scope_key: 'thread:thr-goal', state: 'queued', agent_id: 'dev-b' }),
    makeRun({ id: 'run-pr', scope_key: 'pr:42', state: 'running', agent_id: 'dev-a' }),
    makeRun({ id: 'run-meeting', scope_key: 'thread:thr-meeting-1', state: 'running', agent_id: 'dev-b' }),
    makeRun({ id: 'run-done', scope_key: 'item:item-parent', state: 'succeeded', agent_id: 'dev-a' }),
    makeRun({ id: 'run-other', scope_key: 'item:item-other', state: 'running', agent_id: 'dev-a' }),
  ];

  const work = resolveGoalActiveWork(goal, items, runs);
  assert.deepEqual(
    work.liveRuns.map((r) => r.id),
    ['run-pr', 'run-thread'],
  );
  assert.deepEqual(
    work.activeItems.map((i) => i.id),
    ['item-parent', 'item-child'],
  );
  assert.equal(work.readyItems.length, 1);
  assert.equal(work.blockedItems.length, 1);
  assert.equal(work.totalItems, 5);
  assert.equal(
    formatGoalActiveWorkSummary(work),
    '1 in progress · 1 in review · 1 ready · 1 blocked',
  );
  assert.equal(resolveGoalRunTargetLabel(runs[0], goal, items, meetings), 'Goal thread');
  assert.equal(resolveGoalRunTargetLabel(runs[1], goal, items, meetings), 'PR #42 · Pigment shader');
  assert.equal(resolveGoalRunTargetLabel(runs[2], goal, items, meetings), 'Meeting · Crew Strategy Sync');

  const summary = computeGoalWorkSummary(goal, items, milestones, runs, meetings);
  assert.equal(summary.linkedMilestones.length, 1);
  assert.equal(summary.mergedItems.length, 1);
  assert.equal(summary.milestoneItemIds.has('item-ms'), true);
  assert.equal(summary.checklistStepByTarget.get('item:item-parent'), 'step-1');
  assert.equal(summary.liveRuns.some((r) => r.id === 'run-meeting'), true);
});

test('formatExperimentDelta formats explicit and derived deltas with units', () => {
  assert.equal(formatExperimentDelta({ delta: -12.5 }, 'ms'), '-12.5 ms');
  assert.equal(formatExperimentDelta({ delta: null, baseline_value: 100, result_value: 125 }, 'ops/s'), '+25 ops/s');
  assert.equal(formatExperimentDelta({ delta: null, baseline_value: null, result_value: null }, 'ms'), null);
});

test('resolveGoalTurnBurn prefers live goal metrics, sorts per-agent breakdown, and falls back only when absent', () => {
  // Live 0 beats stale check-in snapshot from an older round.
  const liveZero = resolveGoalTurnBurn(
    { daily_turn_budget: 40, turns_used_today: 0, turns_by_agent: {} },
    { turns_used_today: 18 },
  );
  assert.equal(liveZero.turnsUsedToday, 0);
  assert.equal(liveZero.budgetRatioPct, 0);
  assert.deepEqual(liveZero.byAgent, []);
  assert.equal(formatAgentTurnBreakdown(liveZero.byAgent), null);

  // Older hub without goal.turns_used_today falls back to latest checkin snapshot.
  const fallback = resolveGoalTurnBurn(
    { daily_turn_budget: 20 },
    { turns_used_today: 10 },
  );
  assert.equal(fallback.turnsUsedToday, 10);
  assert.equal(fallback.budgetRatioPct, 50);

  // Live turns_by_agent sorted descending with deterministic tie-breaks and invalid entries filtered.
  const live = resolveGoalTurnBurn(
    {
      daily_turn_budget: 25,
      turns_used_today: 28,
      turns_by_agent: {
        'dev-c': 9,
        'dev-a': 14,
        'dev-b': 9,
        'dev-zero': 0,
        '': 5,
      },
    },
    { turns_used_today: 3 },
  );
  assert.equal(live.turnsUsedToday, 28);
  assert.equal(live.budgetRatioPct, 100);
  assert.deepEqual(live.byAgent, [
    { agent_id: 'dev-a', turns: 14 },
    { agent_id: 'dev-b', turns: 9 },
    { agent_id: 'dev-c', turns: 9 },
  ]);
  assert.equal(formatAgentTurnBreakdown(live.byAgent), 'dev-a 14 · dev-b 9 · dev-c 9');
  assert.equal(
    formatAgentTurnBreakdown(live.byAgent, new Map([['dev-a', 'Agent A']]), 2),
    'Agent A 14 · dev-b 9 · +1',
  );
});

test('splitGoalWorkItems separates open needs_human tasks from agent-driveable and completed tasks', () => {
  const items = [
    makeItem({ id: 'h-open', status: 'ready', needs_human: true }),
    makeItem({ id: 'h-prog', status: 'in_progress', needs_human: true }),
    makeItem({ id: 'h-merged', status: 'merged', needs_human: true }),
    makeItem({ id: 'h-closed', status: 'closed', needs_human: true }),
    makeItem({ id: 'a-open', status: 'ready', needs_human: false }),
    makeItem({ id: 'a-default', status: 'in_progress' }),
  ];

  const split = splitGoalWorkItems(items);
  assert.deepEqual(
    split.humanItems.map((i) => i.id),
    ['h-open', 'h-prog'],
  );
  assert.deepEqual(
    split.agentItems.map((i) => i.id),
    ['h-merged', 'h-closed', 'a-open', 'a-default'],
  );

  // Also exposed through computeGoalWorkSummary.
  const goal = {
    project_slug: 'studio',
    thread_id: null,
    links: items.map((i) => ({
      goal_id: 'g1',
      target_kind: 'item',
      target_id: i.id,
      created_by: 'op',
      created_at: '',
    })),
  };
  const summary = computeGoalWorkSummary(goal, items, [], []);
  assert.deepEqual(
    summary.humanItems.map((i) => i.id),
    ['h-open', 'h-prog'],
  );
  assert.equal(summary.agentItems.length, 4);
});

test('computeGoalChecklistProgress rolls up direct items, subtasks, and milestone items per checklist step', () => {
  const goal = {
    project_slug: 'studio',
    checklist: [
      { id: 'step-1', text: 'Core physics pass', done: false },
      { id: 'step-2', text: 'Render pipeline parity', done: false },
      { id: 'step-3', text: 'Final polish', done: true },
      { id: 'step-empty', text: 'Unlinked manual check', done: false },
    ],
    links: [
      {
        goal_id: 'g1',
        target_kind: 'item',
        target_id: 'item-p1',
        checklist_item_id: 'step-1',
        created_by: 'op',
        created_at: '',
      },
      {
        goal_id: 'g1',
        target_kind: 'milestone',
        target_id: 'ms-step-1',
        checklist_item_id: 'step-1',
        created_by: 'op',
        created_at: '',
      },
      {
        goal_id: 'g1',
        target_kind: 'milestone',
        target_id: 'ms-step-2',
        checklist_item_id: 'step-2',
        created_by: 'op',
        created_at: '',
      },
      {
        goal_id: 'g1',
        target_kind: 'item',
        target_id: 'item-done-step',
        checklist_item_id: 'step-3',
        created_by: 'op',
        created_at: '',
      },
    ],
  };

  const items = [
    // Direct item + child subtask + milestone item for step-1 (also overlapping milestone link to verify dedupe)
    makeItem({ id: 'item-p1', milestone_id: 'ms-step-1', status: 'merged' }),
    makeItem({ id: 'item-c1', parent_id: 'item-p1', status: 'merged' }),
    makeItem({ id: 'item-m1', milestone_id: 'ms-step-1', status: 'in_progress' }),
    // Milestone items for step-2: all merged, step not yet checked off
    makeItem({ id: 'item-s2-a', milestone_id: 'ms-step-2', status: 'merged' }),
    makeItem({ id: 'item-s2-b', milestone_id: 'ms-step-2', status: 'closed' }),
    // Step-3 already done
    makeItem({ id: 'item-done-step', status: 'merged' }),
    // Archived item ignored
    makeItem({ id: 'item-arch', milestone_id: 'ms-step-2', status: 'ready', archived_at: '2027-01-01T00:00:00Z' }),
  ];

  const progress = computeGoalChecklistProgress(goal, items);
  assert.equal(progress['step-1'].total, 3);
  assert.equal(progress['step-1'].merged, 2);
  assert.equal(progress['step-1'].inProgress, 1);
  assert.equal(progress['step-1'].pct, 67);
  assert.equal(progress['step-1'].allMerged, false);
  assert.equal(progress['step-1'].summaryLabel, '2/3 merged · 1 in progress');

  assert.equal(progress['step-2'].total, 2);
  assert.equal(progress['step-2'].merged, 2);
  assert.equal(progress['step-2'].pct, 100);
  assert.equal(progress['step-2'].allMerged, true);
  assert.equal(progress['step-2'].summaryLabel, 'All linked tasks merged — ready for sign-off');

  assert.equal(progress['step-3'].summaryLabel, '1/1 linked tasks merged');
  assert.equal(progress['step-empty'].total, 0);
  assert.equal(progress['step-empty'].summaryLabel, '');
});

test('groupGoalWorkByMilestone and countOpenBlockers organize wave groups and unresolved dependencies', () => {
  const ms1 = makeMilestone({ id: 'ms-1', title: 'Wave 1: Physics', sort_order: 1 });
  const ms2 = makeMilestone({ id: 'ms-2', title: 'Wave 2: Shading', sort_order: 2 });
  const items = [
    makeItem({ id: 'i-done', milestone_id: 'ms-1', status: 'merged' }),
    makeItem({
      id: 'i-blocked',
      milestone_id: 'ms-1',
      status: 'blocked',
      blocked_by: ['i-done', 'i-direct', 'i-direct', 'missing-dep'],
    }),
    makeItem({ id: 'i-direct', status: 'in_progress' }),
  ];

  const groups = groupGoalWorkByMilestone(items, [ms2, ms1]);
  assert.deepEqual(
    groups.map((g) => g.title),
    ['Wave 1: Physics', 'Wave 2: Shading', 'Unassigned / Direct Tasks'],
  );
  assert.equal(groups[0].doneCount, 1);
  assert.equal(groups[0].totalCount, 2);
  assert.equal(groups[0].completionPct, 50);
  assert.equal(groups[1].totalCount, 0);
  assert.equal(groups[2].totalCount, 1);

  const byId = new Map(items.map((i) => [i.id, i]));
  // i-done is merged (resolved), i-direct is open (1), missing-dep is unknown/open (2)
  assert.equal(countOpenBlockers(items[1], byId), 2);
  assert.equal(countOpenBlockers(items[2], byId), 0);
});

test('collectGoalProofItems gathers deduplicated attachments chronologically across evidence, experiments, and step sign-offs', () => {
  const evidence = [
    {
      id: 'ev-1',
      goal_id: 'g1',
      project_slug: 'studio',
      source: 'hub_measured',
      value: 14.2,
      attachment_id: 'att-ev',
      summary: 'Frame pacing capture',
      recorded_by: 'hub',
      created_at: '2027-01-01T10:00:00Z',
    },
    {
      id: 'ev-dup',
      goal_id: 'g1',
      project_slug: 'studio',
      source: 'hypothesis',
      value: null,
      attachment_id: 'att-shared',
      summary: 'Older duplicate ref',
      recorded_by: 'dev-a',
      created_at: '2027-01-01T09:00:00Z',
    },
    {
      id: 'ev-none',
      goal_id: 'g1',
      project_slug: 'studio',
      source: 'checklist',
      attachment_id: null,
      summary: 'No attachment',
      recorded_by: 'op',
      created_at: '2027-01-01T11:00:00Z',
    },
  ];
  const experiments = [
    {
      id: 'exp-1',
      goal_id: 'g1',
      project_slug: 'studio',
      title: 'Tile cache prewarm',
      hypothesis: 'Reduce first-stroke spike',
      status: 'kept',
      delta: -4.5,
      attachment_ids: ['att-shared', 'att-exp'],
      outcome_notes: 'Cut p99 frame time',
      proposed_by: 'dev-b',
      created_at: '2027-01-01T11:30:00Z',
      updated_at: '2027-01-01T12:00:00Z',
    },
  ];
  const stepSubmissions = [
    {
      id: 'sub-1',
      goal_id: 'g1',
      checklist_item_id: 'step-1',
      project_slug: 'studio',
      submitted_by: 'dev-a',
      summary: 'Signed render comparison',
      proof: 'All 4 reference scenes match',
      attachment_ids: ['att-sub'],
      item_ids: [],
      status: 'pending_review',
      created_at: '2027-01-01T13:00:00Z',
    },
  ];

  const proof = collectGoalProofItems(evidence, experiments, stepSubmissions, 'ms');
  assert.deepEqual(
    proof.map((p) => p.attachmentId),
    ['att-sub', 'att-exp', 'att-shared', 'att-ev'],
  );
  assert.equal(proof[0].sourceLabel, 'Step Sign-off');
  assert.equal(proof[0].actor, 'dev-a');
  assert.equal(proof[1].sourceLabel, 'Experiment');
  assert.equal(proof[1].deltaLabel, 'Δ -4.5 ms');
  assert.equal(proof[2].sourceLabel, 'Experiment');
  assert.equal(proof[3].sourceLabel, 'Evidence');
  assert.equal(proof[3].deltaLabel, '14.2 ms');
});
