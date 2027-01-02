/**
 * Pure helpers for the "With Agent" creation tabs on Skills and Autopilots: selectable agent
 * ordering (online-first, humans excluded), starter prompt presets, the `@agent` request bodies
 * that point the agent at the Bridge MCP tools, and submission validation.
 *
 * No React / React Native imports so the module runs directly under `node --test`.
 */
import type { AgentPresence } from '@/types/bridge';

/** Channel every one-shot "With Agent" request (Skills / Autopilots) is posted to. */
export const AGENT_PROMPT_CHANNEL = 'general';

/** Forum category used for collaborative "With Agents" goal-crafting sessions. */
export const GOAL_THREAD_CATEGORY = 'goals';

/** Tag identifying ephemeral goal-drafting sessions shown as Draft cards in Goals and hidden from Threads. */
export const GOAL_DRAFT_THREAD_TAG = 'goal-draft';

/** Default tags applied to goal-crafting draft sessions. */
export const GOAL_THREAD_TAGS = ['goal', GOAL_DRAFT_THREAD_TAG] as const;

/** Maximum length for derived goal-crafting thread titles. */
export const MAX_GOAL_THREAD_TITLE_CHARS = 120;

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

export const GOAL_MCP_TOOLS = {
  list: 'bridge_goal_list',
  get: 'bridge_goal_get',
  upsert: 'bridge_goal_upsert',
  link: 'bridge_goal_link',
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

export const GOAL_PROMPT_PRESETS: readonly AgentPromptPreset[] = [
  {
    label: 'Performance benchmark',
    prompt:
      'Speed up a core flow with a measurable latency or throughput target verified by a benchmark suite.',
  },
  {
    label: 'Quality & feel upgrade',
    prompt:
      'Make a core user experience feel noticeably smoother, more realistic, and higher craft, tracked with concrete qualitative criteria.',
  },
  {
    label: 'Reliability & zero-bug bar',
    prompt:
      'Eliminate crashes, regressions, and edge-case bugs in a critical subsystem with clear pass/fail criteria.',
  },
  {
    label: 'Test & CI coverage',
    prompt:
      'Raise automated unit and end-to-end test coverage on critical workflows so regressions are caught before merge.',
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

export type GoalCraftPreference = 'auto' | 'numeric' | 'checklist';

/** Cleans, strips leading `@`, and deduplicates selected agent handles (preserving order). */
export function normalizeAgentHandles(agentIds: readonly string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of agentIds) {
    const handle = cleanHandle(raw);
    const key = handle.toLowerCase();
    if (!handle || seen.has(key)) continue;
    seen.add(key);
    out.push(handle);
  }
  return out;
}

function truncateChars(raw: string, maxChars: number): string {
  const chars = Array.from(raw);
  if (chars.length <= maxChars) return raw;
  return `${chars.slice(0, Math.max(1, maxChars - 1)).join('').trimEnd()}…`;
}

/**
 * Derives a concise forum thread title for a collaborative goal-crafting thread from an optional
 * working title or the first meaningful line of the user's plain-English brief.
 */
export function deriveGoalThreadTitle(
  explicitTitle: string | null | undefined,
  userPrompt: string,
): string {
  const cleanExplicit = (explicitTitle ?? '').replace(/\s+/g, ' ').trim();
  if (cleanExplicit) {
    const prefixed = /^goal\s*:/i.test(cleanExplicit) ? cleanExplicit : `Goal: ${cleanExplicit}`;
    return truncateChars(prefixed, MAX_GOAL_THREAD_TITLE_CHARS);
  }

  const firstLine =
    userPrompt
      .split(/\r?\n/)
      .map((line) => line.replace(/^[\s>#*\-•]+/, '').replace(/\s+/g, ' ').trim())
      .find(Boolean) ?? '';
  if (!firstLine) return 'Goal: New project goal';

  const sentenceMatch = firstLine.match(/^(.{12,84}?)[.!?](?:\s|$)/);
  const snippet = sentenceMatch ? sentenceMatch[1].trim() : truncateChars(firstLine, 76);
  const prefixed = /^goal\s*:/i.test(snippet) ? snippet : `Goal: ${snippet}`;
  return truncateChars(prefixed, MAX_GOAL_THREAD_TITLE_CHARS);
}

export interface GoalCraftPromptParams {
  agentIds: readonly string[];
  projectSlug: string;
  projectName: string;
  title?: string | null;
  userPrompt: string;
  preferredKind?: GoalCraftPreference;
}

/**
 * Builds the opening post for a dedicated `goals` forum thread where the user and one or more
 * explicitly `@mentioned` agents craft and agree on a goal before calling `bridge_goal_upsert`.
 *
 * Every selected agent is mentioned explicitly by `@handle` (never `@all`) so each chosen agent
 * wakes directly even when the project has a triage `lead_agent`.
 */
export function buildGoalCraftPrompt({
  agentIds,
  projectSlug,
  projectName,
  title,
  userPrompt,
  preferredKind = 'auto',
}: GoalCraftPromptParams): string {
  const handles = normalizeAgentHandles(agentIds);
  const mentionsLine = handles.map((h) => `@${h}`).join(' ');
  const multi = handles.length > 1;
  const slug = projectSlug.trim();
  const name = projectName.trim() || slug;
  const cleanTitle = (title ?? '').replace(/\s+/g, ' ').trim();

  const intro = multi
    ? `${mentionsLine} Let's collaborate to craft and agree on a new goal for **${name}** (\`${slug}\`) in this thread.`
    : `${mentionsLine} Let's craft and agree on a new goal for **${name}** (\`${slug}\`) in this thread.`;

  const metaLines: string[] = [];
  if (cleanTitle) {
    metaLines.push(`Working title: **${cleanTitle}**`);
  }
  if (preferredKind === 'numeric') {
    metaLines.push('Preferred progress mode: **Numeric benchmark** (hub-measured metric).');
  } else if (preferredKind === 'checklist') {
    metaLines.push('Preferred progress mode: **Qualitative checklist** (human-verified criteria).');
  }

  const shapeStep = multi
    ? '2. Share your perspectives, build on each other\u2019s ideas, and propose one concrete goal spec together — covering `title`, `statement` & constraints, `kind` (`numeric` with metric/unit/direction/verify_suite/baseline/target, or `checklist` with concrete verifiable steps), `checkin_cadence` (`manual`, `every_6h`, `daily`, or `on_merge`), `daily_turn_budget`, and `stop_after_flat_checkins`. Ask concise clarifying questions where helpful.'
    : '2. Propose a sharp, concrete goal spec — covering `title`, `statement` & constraints, `kind` (`numeric` with metric/unit/direction/verify_suite/baseline/target, or `checklist` with concrete verifiable steps), `checkin_cadence` (`manual`, `every_6h`, `daily`, or `on_merge`), `daily_turn_budget`, and `stop_after_flat_checkins`. Ask concise clarifying questions where helpful.';

  const lines: string[] = [intro];
  if (metaLines.length > 0) {
    lines.push('', ...metaLines);
  }
  lines.push(
    '',
    'What I want to achieve:',
    quoteRequest(userPrompt),
    '',
    'How we\u2019ll craft this:',
    `1. Inspect existing goals with \`${GOAL_MCP_TOOLS.list}\` (\`project_slug: "${slug}"\`) so we don\u2019t duplicate or conflict with an active objective.`,
    shapeStep,
    `3. **Wait until we agree before creating the goal** (unless I ask you to create it right away). Once I confirm, call \`${GOAL_MCP_TOOLS.upsert}\` with \`project_slug: "${slug}"\`, \`status: "draft"\`, and \`thread_id\` set to this draft session\u2019s ID (from the \`thread:<id>\` channel) \u2014 Bridge will automatically archive this draft session and create a dedicated visible tracking thread for the goal (returned as \`thread_id\`).`,
    '4. Reply with a short summary of the created draft goal and link its new tracking thread (`bridge://thread/<thread_id>`) so I can follow updates, discuss progress, and activate it from the Goals tab.',
  );

  return lines.join('\n');
}

export interface GoalCraftSubmission {
  agentIds: readonly string[];
  projectSlug: string | null | undefined;
  userPrompt: string | null | undefined;
}

/** Returns a user-facing validation error, or `null` when the goal-crafting thread can be started. */
export function validateGoalCraftSubmission({
  agentIds,
  projectSlug,
  userPrompt,
}: GoalCraftSubmission): string | null {
  if (!projectSlug?.trim()) return 'Select a project first.';
  if (normalizeAgentHandles(agentIds).length === 0) {
    return 'Select at least one agent to collaborate with.';
  }
  const prompt = userPrompt?.trim() ?? '';
  if (!prompt) return 'Describe what you want this goal to achieve.';
  if (Array.from(prompt).length < AGENT_PROMPT_MIN_CHARS) {
    return `Add a bit more detail (at least ${AGENT_PROMPT_MIN_CHARS} characters).`;
  }
  return null;
}

/** Short human-readable summary of the selected collaborating agents for buttons and toasts. */
export function formatSelectedAgentsSummary(agents: readonly AgentPresence[]): string {
  if (agents.length === 0) return '';
  if (agents.length === 1) return `@${cleanHandle(agents[0].agent_id)}`;
  if (agents.length === 2) {
    return `@${cleanHandle(agents[0].agent_id)} & @${cleanHandle(agents[1].agent_id)}`;
  }
  return `${agents.length} agents`;
}

/**
 * Returns `true` for ephemeral "With Agents" goal-drafting sessions, which are surfaced as Draft
 * cards in the Goals tab and hidden from the Threads tab and chat search.
 */
export function isGoalDraftSessionThread(
  thread:
    | {
        category?: string | null;
        tags?: readonly string[] | null;
        body?: string | null;
      }
    | null
    | undefined,
): boolean {
  if (!thread) return false;
  if ((thread.tags ?? []).some((tag) => tag.trim().toLowerCase() === GOAL_DRAFT_THREAD_TAG)) {
    return true;
  }
  // Backward compatibility for collaborative goal-crafting sessions started before the explicit
  // `goal-draft` tag was introduced.
  const category = (thread.category ?? '').trim().toLowerCase();
  const body = thread.body ?? '';
  return (
    category === GOAL_THREAD_CATEGORY &&
    /Let['’]s (?:collaborate to )?craft and agree on a new goal for /i.test(body)
  );
}

/** Strips any leading `Goal:` prefix so a draft session card reads cleanly in the Goals grid. */
export function formatGoalDraftTitle(threadTitle: string | null | undefined): string {
  const cleaned = (threadTitle ?? '')
    .trim()
    .replace(/^goal\s*:\s*/i, '')
    .replace(/\s+/g, ' ')
    .trim();
  return cleaned || 'Untitled goal draft';
}

/** Extracts explicitly `@mentioned` agent handles from the opening line of a goal draft session. */
export function extractGoalDraftAgents(body: string | null | undefined): string[] {
  const firstLine = (body ?? '').split(/\r?\n/, 1)[0] ?? '';
  const matches = firstLine.match(/@([a-zA-Z0-9][a-zA-Z0-9._-]*)/g) ?? [];
  return normalizeAgentHandles(matches);
}

/** Extracts the user's plain-English brief from a goal draft session body for card previews. */
export function extractGoalDraftExcerpt(body: string | null | undefined): string {
  const raw = (body ?? '').trim();
  if (!raw) return '';
  const marker = /What I want to achieve:\s*\r?\n([\s\S]*?)(?:\r?\n\s*\r?\nHow we['’]ll craft this:|$)/i;
  const match = raw.match(marker);
  if (match?.[1]) {
    const cleaned = match[1]
      .split(/\r?\n/)
      .map((line) => line.replace(/^\s*>\s?/, '').trim())
      .filter(Boolean)
      .join(' ')
      .replace(/\s+/g, ' ')
      .trim();
    if (cleaned) return cleaned;
  }
  const fallback = raw
    .split(/\r?\n/)
    .map((line) => line.replace(/^[\s>#*\-•]+/, '').trim())
    .find((line) => line && !/^@[a-zA-Z0-9]/.test(line));
  return fallback ?? '';
}
