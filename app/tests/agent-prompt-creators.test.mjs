// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  AGENT_PROMPT_CHANNEL,
  AUTOPILOT_MCP_TOOLS,
  AUTOPILOT_PROMPT_PRESETS,
  applyPromptPreset,
  buildAutopilotAgentPrompt,
  buildGoalCraftPrompt,
  buildSkillAgentPrompt,
  deriveGoalThreadTitle,
  extractGoalDraftAgents,
  extractGoalDraftExcerpt,
  formatGoalDraftTitle,
  formatSelectedAgentsSummary,
  GOAL_DRAFT_THREAD_TAG,
  GOAL_MCP_TOOLS,
  GOAL_PROMPT_PRESETS,
  GOAL_THREAD_CATEGORY,
  GOAL_THREAD_TAGS,
  isGoalDraftSessionThread,
  isHumanPresence,
  normalizeAgentHandles,
  SKILL_MCP_TOOLS,
  SKILL_PROMPT_PRESETS,
  sortSelectableAgents,
  validateAgentPromptSubmission,
  validateGoalCraftSubmission,
} from '../src/lib/agent-prompt-creators.ts';

function agent(agent_id, display_name, online, extra = {}) {
  return {
    agent_id,
    display_name,
    model: 'model-x',
    environment: 'mac',
    capabilities: [],
    last_seen_at: '2026-01-01T00:00:00Z',
    online,
    ...extra,
  };
}

// ---------- sortSelectableAgents ----------

test('sortSelectableAgents puts online agents first, then sorts alphabetically by display name', () => {
  const sorted = sortSelectableAgents([
    agent('zeta-dev', 'Zeta', false),
    agent('beta-dev', 'beta', true),
    agent('alpha-dev', 'Alpha', false),
    agent('gamma-dev', 'Gamma', true),
  ]);
  assert.deepEqual(
    sorted.map((a) => a.agent_id),
    ['beta-dev', 'gamma-dev', 'alpha-dev', 'zeta-dev'],
  );
});

test('sortSelectableAgents falls back to agent_id when display name is empty', () => {
  const sorted = sortSelectableAgents([agent('mango', '', true), agent('apple', '', true)]);
  assert.deepEqual(sorted.map((a) => a.agent_id), ['apple', 'mango']);
});

test('sortSelectableAgents drops blank and duplicate agent ids', () => {
  const sorted = sortSelectableAgents([
    agent('', 'Ghost', true),
    agent('   ', 'Spaces', true),
    agent('dev-a', 'Dev A', true),
    agent('DEV-A', 'Dev A again', false),
  ]);
  assert.deepEqual(sorted.map((a) => a.agent_id), ['dev-a']);
});

test('sortSelectableAgents excludes human accounts by role, kind, environment, and member ids', () => {
  const sorted = sortSelectableAgents(
    [
      agent('dev-a', 'Dev A', true),
      agent('owner', 'Owner', true, { role: 'human' }),
      agent('visitor', 'Visitor', true, { kind: 'Human' }),
      agent('browser', 'Browser', true, { environment: 'human' }),
      agent('Teammate', 'Teammate', true),
      agent('dev-b', 'Dev B', false),
    ],
    { humanIds: ['teammate'] },
  );
  assert.deepEqual(sorted.map((a) => a.agent_id), ['dev-a', 'dev-b']);
});

test('sortSelectableAgents accepts a Map key iterator for human ids and does not mutate input', () => {
  const input = [agent('b', 'B', false), agent('a', 'A', true), agent('human-1', 'H', true)];
  const snapshot = input.map((a) => a.agent_id);
  const humans = new Map([['human-1', { handle: 'human-1' }]]);
  const sorted = sortSelectableAgents(input, { humanIds: humans.keys() });
  assert.deepEqual(sorted.map((a) => a.agent_id), ['a', 'b']);
  assert.deepEqual(input.map((a) => a.agent_id), snapshot);
});

test('isHumanPresence treats agents as non-human by default', () => {
  assert.equal(isHumanPresence(agent('dev-a', 'Dev A', true)), false);
  assert.equal(isHumanPresence(agent('dev-a', 'Dev A', true), new Set(['dev-a'])), true);
});

// ---------- presets ----------

test('prompt presets are 3-4 non-empty, unique chips', () => {
  for (const presets of [SKILL_PROMPT_PRESETS, AUTOPILOT_PROMPT_PRESETS]) {
    assert.ok(presets.length >= 3 && presets.length <= 4);
    const labels = new Set(presets.map((p) => p.label));
    assert.equal(labels.size, presets.length);
    for (const p of presets) {
      assert.ok(p.label.trim().length > 0);
      assert.ok(p.prompt.trim().length >= 4);
    }
  }
  assert.ok(SKILL_PROMPT_PRESETS.some((p) => p.label === 'Code review checklist'));
  assert.ok(AUTOPILOT_PROMPT_PRESETS.some((p) => p.label === 'Wake author on CI failure'));
});

test('applyPromptPreset replaces an empty box and appends otherwise without duplicating', () => {
  assert.equal(applyPromptPreset('', '  Do X  '), 'Do X');
  assert.equal(applyPromptPreset('   \n', 'Do X'), 'Do X');
  assert.equal(applyPromptPreset('Mine', 'Do X'), 'Mine\nDo X');
  assert.equal(applyPromptPreset('Mine\n\n', 'Do X'), 'Mine\nDo X');
  assert.equal(applyPromptPreset('Mine\nDo X', 'Do X'), 'Mine\nDo X');
});

// ---------- buildSkillAgentPrompt ----------

const SKILL_BASE = {
  agentId: 'dev-a',
  projectSlug: 'acme-app',
  projectName: 'Acme App',
  userPrompt: 'A runbook for flaky integration tests',
};

test('buildSkillAgentPrompt (project scope) mentions the agent and targets bridge_skill_create with project_slug', () => {
  const body = buildSkillAgentPrompt({ ...SKILL_BASE, scope: 'project' });
  assert.ok(body.startsWith('@dev-a '));
  assert.match(body, /project skill/);
  assert.match(body, /\*\*Acme App\*\* \(`acme-app`\)/);
  assert.ok(body.includes('`bridge_skill_list`'));
  assert.ok(body.includes('`bridge_skill_create` with `project_slug: "acme-app"`'));
  assert.ok(!body.includes('hub_global'));
  assert.ok(!body.includes('bridge_skill_update'));
  assert.ok(body.includes('> A runbook for flaky integration tests'));
});

test('buildSkillAgentPrompt (hub_global scope) passes scope: "hub_global"', () => {
  const body = buildSkillAgentPrompt({ ...SKILL_BASE, scope: 'hub_global' });
  assert.match(body, /Hub-global default/);
  assert.ok(body.includes('`bridge_skill_create` with `scope: "hub_global"`'));
  assert.ok(!body.includes('`bridge_skill_create` with `project_slug'));
});

test('buildSkillAgentPrompt (editing) targets bridge_skill_update with the skill id', () => {
  const body = buildSkillAgentPrompt({
    ...SKILL_BASE,
    scope: 'project',
    editingSkill: { id: 'skill-123', name: 'flaky-tests' },
  });
  assert.match(body, /refine the existing skill \*\*flaky-tests\*\* \(`skill-123`\)/);
  assert.ok(body.includes('`bridge_skill_update` with `id: "skill-123"`'));
  assert.ok(!body.includes('`bridge_skill_create`'));
  assert.ok(body.includes('`bridge_skill_list`'));
});

test('buildSkillAgentPrompt ignores an editing skill with a blank id', () => {
  const body = buildSkillAgentPrompt({ ...SKILL_BASE, scope: 'project', editingSkill: { id: ' ', name: 'x' } });
  assert.ok(body.includes('`bridge_skill_create`'));
  assert.ok(!body.includes('bridge_skill_update'));
});

test('buildSkillAgentPrompt instructs SKILL.md v2 activation, triggers, and evals', () => {
  const body = buildSkillAgentPrompt({ ...SKILL_BASE, scope: 'project' });
  assert.ok(body.includes('SKILL.md v2'));
  assert.ok(body.includes('`activation`'));
  for (const mode of ['`always`', '`triggered`', '`manual`']) assert.ok(body.includes(mode));
  for (const field of ['`paths`', '`keywords`', '`error_patterns`', '`semantic_phrases`']) {
    assert.ok(body.includes(field), `missing ${field}`);
  }
  assert.ok(body.includes('`evals`'));
  assert.ok(body.includes('`should_fire`'));
  assert.ok(body.includes('`must_not_fire`'));
  assert.match(body, /concise summary/);
});

test('buildSkillAgentPrompt strips leading @ and quotes multi-line requests', () => {
  const body = buildSkillAgentPrompt({
    ...SKILL_BASE,
    agentId: '@@dev-a',
    scope: 'project',
    userPrompt: '  line one\nline two  ',
  });
  assert.ok(body.startsWith('@dev-a '));
  assert.ok(body.includes('> line one\n> line two'));
});

test('SKILL_MCP_TOOLS uses the locked tool names', () => {
  assert.deepEqual(SKILL_MCP_TOOLS, {
    list: 'bridge_skill_list',
    create: 'bridge_skill_create',
    update: 'bridge_skill_update',
  });
});

// ---------- buildAutopilotAgentPrompt ----------

test('buildAutopilotAgentPrompt targets bridge_autopilot_list/create with the project slug', () => {
  const body = buildAutopilotAgentPrompt({
    agentId: 'dev-b',
    projectSlug: 'acme-app',
    projectName: 'Acme App',
    userPrompt: 'Clean caches every 12 hours',
  });
  assert.ok(body.startsWith('@dev-b '));
  assert.match(body, /autopilot rule for \*\*Acme App\*\* \(`acme-app`\)/);
  assert.ok(body.includes('`bridge_autopilot_list` (`project_slug: "acme-app"`)'));
  assert.ok(body.includes('`bridge_autopilot_create` with `project_slug: "acme-app"`'));
  assert.ok(body.includes('> Clean caches every 12 hours'));
});

test('buildAutopilotAgentPrompt lists every rule field the agent must set', () => {
  const body = buildAutopilotAgentPrompt({
    agentId: 'dev-b',
    projectSlug: 'acme-app',
    projectName: '',
    userPrompt: 'Daily audit',
  });
  for (const field of [
    '`trigger`',
    '`action`',
    '`schedule_interval_mins`',
    '`schedule`',
    '`target_agent`',
    '`channel`',
    '`prompt_template`',
    '`cooldown_secs`',
  ]) {
    assert.ok(body.includes(field), `missing ${field}`);
  }
  // Falls back to the slug when the project name is empty.
  assert.match(body, /\*\*acme-app\*\* \(`acme-app`\)/);
  assert.match(body, /concise summary/);
});

test('AUTOPILOT_MCP_TOOLS uses the locked tool names and requests go to #general', () => {
  assert.deepEqual(AUTOPILOT_MCP_TOOLS, {
    list: 'bridge_autopilot_list',
    create: 'bridge_autopilot_create',
    update: 'bridge_autopilot_update',
  });
  assert.equal(AGENT_PROMPT_CHANNEL, 'general');
});

// ---------- validateAgentPromptSubmission ----------

test('validateAgentPromptSubmission requires a project, an agent, and a 4+ char prompt', () => {
  const ok = { agentId: 'dev-a', projectSlug: 'acme-app', userPrompt: 'Make a skill' };
  assert.equal(validateAgentPromptSubmission(ok), null);
  assert.match(validateAgentPromptSubmission({ ...ok, projectSlug: '' }), /project/i);
  assert.match(validateAgentPromptSubmission({ ...ok, projectSlug: '   ' }), /project/i);
  assert.match(validateAgentPromptSubmission({ ...ok, projectSlug: null }), /project/i);
  assert.match(validateAgentPromptSubmission({ ...ok, agentId: '' }), /agent/i);
  assert.match(validateAgentPromptSubmission({ ...ok, agentId: undefined }), /agent/i);
  assert.match(validateAgentPromptSubmission({ ...ok, userPrompt: '' }), /describe/i);
  assert.match(validateAgentPromptSubmission({ ...ok, userPrompt: '   ' }), /describe/i);
  assert.match(validateAgentPromptSubmission({ ...ok, userPrompt: ' abc ' }), /at least 4/);
  assert.equal(validateAgentPromptSubmission({ ...ok, userPrompt: ' abcd ' }), null);
});

test('validateAgentPromptSubmission checks the project before the agent and the prompt', () => {
  assert.match(validateAgentPromptSubmission({ agentId: '', projectSlug: '', userPrompt: '' }), /project/i);
  assert.match(validateAgentPromptSubmission({ agentId: '', projectSlug: 'p', userPrompt: '' }), /agent/i);
});

// ---------- Collaborative Goal Crafting (multi-agent) ----------

test('GOAL_PROMPT_PRESETS are 3-4 unique non-empty chips and GOAL_MCP_TOOLS are locked', () => {
  assert.ok(GOAL_PROMPT_PRESETS.length >= 3 && GOAL_PROMPT_PRESETS.length <= 4);
  const labels = new Set(GOAL_PROMPT_PRESETS.map((p) => p.label));
  assert.equal(labels.size, GOAL_PROMPT_PRESETS.length);
  for (const p of GOAL_PROMPT_PRESETS) {
    assert.ok(p.label.trim().length > 0);
    assert.ok(p.prompt.trim().length >= 4);
  }
  assert.equal(GOAL_THREAD_CATEGORY, 'goals');
  assert.equal(GOAL_DRAFT_THREAD_TAG, 'goal-draft');
  assert.deepEqual([...GOAL_THREAD_TAGS], ['goal', 'goal-draft']);
  assert.deepEqual(GOAL_MCP_TOOLS, {
    list: 'bridge_goal_list',
    get: 'bridge_goal_get',
    upsert: 'bridge_goal_upsert',
    link: 'bridge_goal_link',
  });
});

test('normalizeAgentHandles strips @, trims, and deduplicates case-insensitively', () => {
  assert.deepEqual(
    normalizeAgentHandles([' @claude-dev ', 'gemini-dev', 'CLAUDE-DEV', '', '  ', '@@codex']),
    ['claude-dev', 'gemini-dev', 'codex'],
  );
});

test('deriveGoalThreadTitle uses explicit title or extracts first line of prompt with Goal: prefix', () => {
  assert.equal(
    deriveGoalThreadTitle('Cut checkout latency 10x', 'ignored prompt'),
    'Goal: Cut checkout latency 10x',
  );
  assert.equal(
    deriveGoalThreadTitle('Goal: Already prefixed', 'ignored'),
    'Goal: Already prefixed',
  );
  assert.equal(
    deriveGoalThreadTitle('', 'Make editor rendering feel ultra responsive. Support desktop and mobile.'),
    'Goal: Make editor rendering feel ultra responsive',
  );
  assert.equal(deriveGoalThreadTitle('', '   '), 'Goal: New project goal');
});

test('buildGoalCraftPrompt mentions every selected agent explicitly (never @all) and requires agreement before upsert', () => {
  const multi = buildGoalCraftPrompt({
    agentIds: ['dev-a', '@dev-b', 'DEV-A'],
    projectSlug: 'acme-app',
    projectName: 'Acme App',
    title: 'Polish editor responsiveness',
    userPrompt: 'Smooth frame pacing, crisp interactions, zero dropped input.',
    preferredKind: 'checklist',
  });
  assert.ok(multi.startsWith('@dev-a @dev-b '));
  assert.ok(!multi.includes('@all'));
  assert.match(multi, /collaborate to craft and agree on a new goal for \*\*Acme App\*\* \(`acme-app`\)/);
  assert.ok(multi.includes('Working title: **Polish editor responsiveness**'));
  assert.ok(multi.includes('Qualitative checklist'));
  assert.ok(multi.includes('> Smooth frame pacing, crisp interactions, zero dropped input.'));
  assert.ok(multi.includes('`bridge_goal_list` (`project_slug: "acme-app"`)'));
  assert.ok(multi.includes('`bridge_goal_upsert`'));
  assert.ok(multi.includes('`thread_id`'));
  assert.ok(multi.includes('dedicated visible tracking thread'));
  assert.ok(multi.includes('`bridge://thread/<thread_id>`'));
  assert.ok(multi.includes('`every_6h`'));
  assert.match(multi, /Wait until we agree before creating the goal/);

  const single = buildGoalCraftPrompt({
    agentIds: ['dev-a'],
    projectSlug: 'acme-app',
    projectName: '',
    userPrompt: 'Cut request latency below 4ms',
    preferredKind: 'numeric',
  });
  assert.ok(single.startsWith('@dev-a Let\'s craft and agree'));
  assert.match(single, /\*\*acme-app\*\* \(`acme-app`\)/);
  assert.ok(single.includes('Numeric benchmark'));
  assert.ok(!single.includes('Working title:'));
});

test('validateGoalCraftSubmission validates project, at least one agent, and 4+ char brief', () => {
  const ok = { agentIds: ['dev-a', 'dev-b'], projectSlug: 'acme-app', userPrompt: 'Faster builds' };
  assert.equal(validateGoalCraftSubmission(ok), null);
  assert.match(validateGoalCraftSubmission({ ...ok, projectSlug: '' }), /project/i);
  assert.match(validateGoalCraftSubmission({ ...ok, agentIds: [] }), /at least one agent/i);
  assert.match(validateGoalCraftSubmission({ ...ok, agentIds: ['  ', '@'] }), /at least one agent/i);
  assert.match(validateGoalCraftSubmission({ ...ok, userPrompt: '' }), /describe/i);
  assert.match(validateGoalCraftSubmission({ ...ok, userPrompt: 'abc' }), /at least 4/);
});

test('formatSelectedAgentsSummary formats 0, 1, 2, and 3+ agents cleanly', () => {
  assert.equal(formatSelectedAgentsSummary([]), '');
  assert.equal(formatSelectedAgentsSummary([agent('dev-a', 'Dev A', true)]), '@dev-a');
  assert.equal(
    formatSelectedAgentsSummary([agent('dev-a', 'Dev A', true), agent('dev-b', 'Dev B', true)]),
    '@dev-a & @dev-b',
  );
  assert.equal(
    formatSelectedAgentsSummary([
      agent('dev-a', 'Dev A', true),
      agent('dev-b', 'Dev B', true),
      agent('dev-c', 'Dev C', false),
    ]),
    '3 agents',
  );
});

test('isGoalDraftSessionThread matches explicit goal-draft tag and legacy crafting threads only', () => {
  assert.equal(
    isGoalDraftSessionThread({ category: 'goals', tags: ['goal', 'goal-draft'], body: 'anything' }),
    true,
  );
  assert.equal(
    isGoalDraftSessionThread({ category: 'goals', tags: [' GOAL-DRAFT '], body: '' }),
    true,
  );
  // Legacy crafting session started before `goal-draft` tag existed:
  assert.equal(
    isGoalDraftSessionThread({
      category: 'goals',
      tags: ['goal'],
      body: "@dev-a @dev-b Let's collaborate to craft and agree on a new goal for **Acme** (`acme`).",
    }),
    true,
  );
  // Normal auto-created goal tracking thread stays visible in Threads:
  assert.equal(
    isGoalDraftSessionThread({
      category: 'goals',
      tags: ['goal'],
      body: 'Dedicated tracking thread for goal **Cut latency 10x**.',
    }),
    false,
  );
  assert.equal(
    isGoalDraftSessionThread({ category: 'general', tags: [], body: 'Regular discussion' }),
    false,
  );
  assert.equal(isGoalDraftSessionThread(null), false);
});

test('formatGoalDraftTitle, extractGoalDraftAgents, and extractGoalDraftExcerpt parse draft prompts cleanly', () => {
  assert.equal(formatGoalDraftTitle('Goal: Ultra-responsive editor'), 'Ultra-responsive editor');
  assert.equal(formatGoalDraftTitle('  goal:   Cut API latency  '), 'Cut API latency');
  assert.equal(formatGoalDraftTitle(''), 'Untitled goal draft');

  const body = buildGoalCraftPrompt({
    agentIds: ['dev-a', 'dev-b'],
    projectSlug: 'acme-app',
    projectName: 'Acme App',
    title: 'Ultra-responsive editor',
    userPrompt: 'Make the core editor feel instant.\nZero dropped frames across views.',
    preferredKind: 'checklist',
  });
  assert.deepEqual(extractGoalDraftAgents(body), ['dev-a', 'dev-b']);
  assert.equal(
    extractGoalDraftExcerpt(body),
    'Make the core editor feel instant. Zero dropped frames across views.',
  );
});
