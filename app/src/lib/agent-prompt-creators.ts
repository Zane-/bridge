/**
 * Pure helpers for the "With Agent" creation tabs on Skills and Autopilots: selectable agent
 * ordering (online-first, humans excluded), starter prompt presets, the `@agent` request bodies
 * that point the agent at the Bridge MCP tools, and submission validation.
 *
 * No React / React Native imports so the module runs directly under `node --test`.
 */
import type { AgentPresence } from '@/types/bridge';

/** Channel every "With Agent" request is posted to. */
export const AGENT_PROMPT_CHANNEL = 'general';

/** Minimum trimmed length of the plain-English request. */
export const AGENT_PROMPT_MIN_CHARS = 4;

/** Locked Bridge MCP tool names the agent is instructed to call. */
export const SKILL_MCP_TOOLS = {
  list: 'bridge_skill_list',
  create: 'bridge_skill_create',
  update: 'bridge_skill_update',
} as const;

export const AUTOPILOT_MCP_TOOLS = {
  list: 'bridge_autopilot_list',
  create: 'bridge_autopilot_create',
  update: 'bridge_autopilot_update',
} as const;

export interface AgentPromptPreset {
  /** Short chip label. */
  label: string;
  /** Text inserted into the request box when the chip is tapped. */
  prompt: string;
}

export const SKILL_PROMPT_PRESETS: readonly AgentPromptPreset[] = [
  {
    label: 'Debugging runbook + triggers',
    prompt:
      'A debugging runbook for our most common build and test failures, triggered by the matching error patterns and touched paths.',
  },
  {
    label: 'Code review checklist',
    prompt:
      'A code review checklist covering correctness, error handling, tests, and naming conventions, active in review turns.',
  },
  {
    label: 'Release & deploy workflow',
    prompt:
      'A step-by-step release and deploy workflow (versioning, changelog, tagging, rollback), triggered by release and deploy keywords.',
  },
  {
    label: 'Testing conventions',
    prompt:
      'Our testing conventions: where tests live, naming, fixtures, and how to run the suite, triggered when test files are touched.',
  },
];

export const AUTOPILOT_PROMPT_PRESETS: readonly AgentPromptPreset[] = [
  {
    label: 'Scheduled cache cleanup',
    prompt: 'Clean up stale language build caches every 12 hours and report the result in #general.',
  },
  {
    label: 'Wake author on CI failure',
    prompt: 'Wake the PR author in the item thread whenever GitHub CI checks start failing on their PR.',
  },
  {
    label: 'Auto-merge green approved PRs',
    prompt: 'Auto-merge PRs once CI is green and the cross-model review has approved the exact head.',
  },
  {
    label: 'Daily stale PR audit',
    prompt: 'Run a daily health audit that flags stale PRs and idle work, posting a summary in #general.',
  },
];

export interface SelectableAgentOptions {
  /** Lower-cased (or any-case) handles/ids of human collaborators to exclude. */
  humanIds?: Iterable<string>;
}

/**
 * Returns `true` when a presence row describes a human account rather than an agent. Presence rows
 * normally carry no role, so we also honor an optional `role`/`kind` field and explicit human ids.
 */
export function isHumanPresence(agent: AgentPresence, humanIds?: ReadonlySet<string>): boolean {
  const extra = agent as AgentPresence & { role?: unknown; kind?: unknown };
  const role = typeof extra.role === 'string' ? extra.role.trim().toLowerCase() : '';
  const kind = typeof extra.kind === 'string' ? extra.kind.trim().toLowerCase() : '';
  if (role === 'human' || kind === 'human') return true;
  if ((agent.environment ?? '').trim().toLowerCase() === 'human') return true;
  const id = agent.agent_id?.trim().toLowerCase() ?? '';
  return Boolean(id && humanIds?.has(id));
}

/** Agents that can be mentioned to create a skill/autopilot: online first, then alphabetical. */
export function sortSelectableAgents(
  agents: readonly AgentPresence[],
  options: SelectableAgentOptions = {},
): AgentPresence[] {
  const humanIds = new Set<string>();
  for (const id of options.humanIds ?? []) {
    const key = id.trim().toLowerCase();
    if (key) humanIds.add(key);
  }
  const seen = new Set<string>();
  return agents
    .filter((a) => {
      const id = a.agent_id?.trim().toLowerCase() ?? '';
      if (!id || seen.has(id) || isHumanPresence(a, humanIds)) return false;
      seen.add(id);
      return true;
    })
    .sort((a, b) => {
      if (a.online !== b.online) return a.online ? -1 : 1;
      const aLabel = (a.display_name || a.agent_id).toLowerCase();
      const bLabel = (b.display_name || b.agent_id).toLowerCase();
      return aLabel.localeCompare(bLabel) || a.agent_id.localeCompare(b.agent_id);
    });
}

/**
 * Inserts a starter preset into the request box: replaces an empty box, otherwise appends on a new
 * line (skipping exact duplicates).
 */
export function applyPromptPreset(current: string, preset: string): string {
  const trimmedPreset = preset.trim();
  const trimmedCurrent = current.trimEnd();
  if (!trimmedCurrent.trim()) return trimmedPreset;
  if (trimmedCurrent.includes(trimmedPreset)) return current;
  return `${trimmedCurrent}\n${trimmedPreset}`;
}

export interface SkillAgentPromptParams {
  agentId: string;
  projectSlug: string;
  projectName: string;
  scope: 'project' | 'hub_global';
  userPrompt: string;
  editingSkill?: { id: string; name: string } | null;
}

function cleanHandle(agentId: string): string {
  return agentId.trim().replace(/^@+/, '');
}

function quoteRequest(userPrompt: string): string {
  return userPrompt
    .trim()
    .split(/\r?\n/)
    .map((line) => `> ${line}`)
    .join('\n');
}

export function buildSkillAgentPrompt({
  agentId,
  projectSlug,
  projectName,
  scope,
  userPrompt,
  editingSkill,
}: SkillAgentPromptParams): string {
  const handle = cleanHandle(agentId);
  const slug = projectSlug.trim();
  const name = projectName.trim() || slug;
  const isGlobal = scope === 'hub_global';
  const editing = editingSkill && editingSkill.id.trim() ? editingSkill : null;

  const target = isGlobal
    ? `a **Hub-global default** skill (applies to every project; seen from **${name}** \`${slug}\`)`
    : `a **project skill** for **${name}** (\`${slug}\`)`;
  const headline = editing
    ? `@${handle} Please refine the existing skill **${editing.name}** (\`${editing.id}\`) for **${name}** (\`${slug}\`).`
    : `@${handle} Please create ${target}.`;

  const scopeArg = isGlobal ? '`scope: "hub_global"`' : `\`project_slug: "${slug}"\``;
  const writeStep = editing
    ? `2. Call \`${SKILL_MCP_TOOLS.update}\` with \`id: "${editing.id}"\`, changing only what the request needs.`
    : `2. Call \`${SKILL_MCP_TOOLS.create}\` with ${scopeArg}, a short kebab-case \`name\`, a one-line \`description\`, \`modes\`, and a clear Markdown \`body\` playbook.`;

  return [
    headline,
    '',
    'Request:',
    quoteRequest(userPrompt),
    '',
    'Steps:',
    `1. Inspect existing skills with \`${SKILL_MCP_TOOLS.list}\` (\`project_slug: "${slug}"\`) so you don't duplicate or shadow one by name.`,
    writeStep,
    '3. Follow SKILL.md v2: set `activation` (`mode`: `always`, `triggered`, or `manual`; plus `priority` and `min_similarity_bps` when triggered).',
    '4. For triggered skills, set precise `triggers`: `paths`, `keywords`, `error_patterns`, and `semantic_phrases`.',
    '5. Add `evals` with `should_fire` and `must_not_fire` cases (each a `query`, optional `touched_paths`) that prove the triggers are precise.',
    '6. Reply here with a concise summary: name, scope, activation, triggers, and eval counts.',
  ].join('\n');
}

export interface AutopilotAgentPromptParams {
  agentId: string;
  projectSlug: string;
  projectName: string;
  userPrompt: string;
}

export function buildAutopilotAgentPrompt({
  agentId,
  projectSlug,
  projectName,
  userPrompt,
}: AutopilotAgentPromptParams): string {
  const handle = cleanHandle(agentId);
  const slug = projectSlug.trim();
  const name = projectName.trim() || slug;
  return [
    `@${handle} Please create an autopilot rule for **${name}** (\`${slug}\`).`,
    '',
    'Request:',
    quoteRequest(userPrompt),
    '',
    'Steps:',
    `1. Inspect existing rules with \`${AUTOPILOT_MCP_TOOLS.list}\` (\`project_slug: "${slug}"\`) so you don't duplicate one; use \`${AUTOPILOT_MCP_TOOLS.update}\` instead if a matching rule already exists.`,
    `2. Call \`${AUTOPILOT_MCP_TOOLS.create}\` with \`project_slug: "${slug}"\`, a clear \`name\` and \`description\`, and a valid \`trigger\` + \`action\` pair.`,
    '3. Set `schedule_interval_mins` (5–10080) when `trigger` is `schedule`; set `target_agent` (`author`, `opposite_reviewer`, or a handle) and `prompt_template` for `post_wakeup`.',
    '4. Choose the reporting `channel` and a sensible `cooldown_secs` (30–86400).',
    '5. Reply here with a concise summary: name, trigger → action, schedule, target, channel, and cooldown.',
  ].join('\n');
}

export interface AgentPromptSubmission {
  agentId: string | null | undefined;
  projectSlug: string | null | undefined;
  userPrompt: string | null | undefined;
}

/** Returns a user-facing error, or `null` when the request can be sent. */
export function validateAgentPromptSubmission({
  agentId,
  projectSlug,
  userPrompt,
}: AgentPromptSubmission): string | null {
  if (!projectSlug?.trim()) return 'Select a project first.';
  if (!agentId?.trim()) return 'Select an agent to ask.';
  const prompt = userPrompt?.trim() ?? '';
  if (!prompt) return 'Describe what you want the agent to create.';
  if (Array.from(prompt).length < AGENT_PROMPT_MIN_CHARS) {
    return `Add a bit more detail (at least ${AGENT_PROMPT_MIN_CHARS} characters).`;
  }
  return null;
}
