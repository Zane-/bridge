import type {
  FlowBlockDefinition,
  FlowBudgetStatus,
  FlowCategory,
  FlowDryRunMode,
  FlowGraphEdge,
  FlowGraphLayout,
  FlowGraphNode,
  FlowInputWidget,
  FlowLastTriggerEvent,
  FlowLimits,
  FlowListFilter,
  FlowRecord,
  FlowRunState,
  FlowRunSummary,
  FlowRuntime,
  FlowSideEffects,
  FlowSpec,
  FlowStepSpec,
  FlowStepState,
  FlowUsageSummary,
  FlowValidationIssue,
  MagicVariableGroup,
} from '../types/flows';

export interface FlowCategoryVisual {
  label: string;
  icon: string;
  dark: string;
  light: string;
}

export const FLOW_CATEGORY_META: Record<FlowCategory, FlowCategoryVisual> = {
  core: { label: 'Triggers', icon: 'now', dark: '#38bdf8', light: '#075985' },
  logic: { label: 'Logic', icon: 'code-branch', dark: '#94a3b8', light: '#475569' },
  github: { label: 'Git / GitHub', icon: 'code-branch', dark: '#a78bfa', light: '#6d28d9' },
  dev: { label: 'Dev & Tests', icon: 'terminal', dark: '#38bdf8', light: '#075985' },
  bridge: { label: 'Bridge', icon: 'layers', dark: '#2dd4bf', light: '#0f766e' },
  agent: { label: 'Agents', icon: 'sparkles', dark: '#f59e0b', light: '#92400e' },
  custom: { label: 'Custom', icon: 'layers', dark: '#38bdf8', light: '#075985' },
};

export const FLOW_RUNTIME_META: Record<
  FlowRuntime,
  { label: string; short: string; tone: 'accent' | 'warning' }
> = {
  deterministic: { label: 'Deterministic', short: 'Det', tone: 'accent' },
  hybrid: { label: 'Hybrid', short: 'Hybrid', tone: 'warning' },
  agentic: { label: 'Agentic', short: 'Agentic', tone: 'warning' },
};

export const FLOW_SIDE_EFFECT_META: Record<
  FlowSideEffects,
  { label: string; tone: 'muted' | 'neutral' | 'accent' | 'warning' }
> = {
  none: { label: 'Pure Logic', tone: 'muted' },
  read_only: { label: 'Read-only', tone: 'neutral' },
  workspace_write: { label: 'Workspace Write', tone: 'warning' },
  bridge_write: { label: 'Bridge Write', tone: 'accent' },
  external_write: { label: 'External Write', tone: 'warning' },
  human_gate: { label: 'Approval Gate', tone: 'warning' },
};

export const FLOW_STATE_META: Record<
  FlowStepState | FlowRunState,
  { label: string; tone: 'muted' | 'accent' | 'warning' | 'success' | 'danger' }
> = {
  queued: { label: 'Queued', tone: 'muted' },
  running: { label: 'Running', tone: 'accent' },
  waiting_approval: { label: 'Waiting Approval', tone: 'warning' },
  waiting_event: { label: 'Waiting Event', tone: 'warning' },
  succeeded: { label: 'Succeeded', tone: 'success' },
  failed: { label: 'Failed', tone: 'danger' },
  skipped: { label: 'Skipped', tone: 'muted' },
  cancelled: { label: 'Cancelled', tone: 'muted' },
  simulated: { label: 'Simulated', tone: 'accent' },
};

export interface FlowStepLane {
  key: string;
  label: string;
  kind: 'branches' | 'cases' | 'default' | 'body' | 'try' | 'catch' | 'finally';
  steps: FlowStepSpec[];
}

/** Extracts all nested child lanes for any control-flow step cleanly. */
export function getStepLanes(step: FlowStepSpec): FlowStepLane[] {
  const lanes: FlowStepLane[] = [];
  if (step.branches) {
    for (const [key, steps] of Object.entries(step.branches)) {
      lanes.push({
        key,
        label: key === 'then' ? 'Then' : key === 'else' ? 'Else' : `Branch: ${key}`,
        kind: 'branches',
        steps: steps ?? [],
      });
    }
  }
  if (step.cases) {
    for (const [key, steps] of Object.entries(step.cases)) {
      lanes.push({
        key,
        label: `Case: ${key}`,
        kind: 'cases',
        steps: steps ?? [],
      });
    }
  }
  if (step.default) {
    lanes.push({ key: 'default', label: 'Default', kind: 'default', steps: step.default });
  }
  if (step.body) {
    lanes.push({ key: 'body', label: 'For Each Body', kind: 'body', steps: step.body });
  }
  if (step.try) {
    lanes.push({ key: 'try', label: 'Try', kind: 'try', steps: step.try });
  }
  if (step.catch) {
    lanes.push({ key: 'catch', label: 'Catch / Compensate', kind: 'catch', steps: step.catch });
  }
  if (step.finally) {
    lanes.push({ key: 'finally', label: 'Finally', kind: 'finally', steps: step.finally });
  }
  return lanes;
}

export interface FlattenedStepEntry {
  step: FlowStepSpec;
  parentStepId: string | null;
  laneKey: string | null;
  depth: number;
}

/** Recursively flattens all steps in topological execution order. */
export function flattenFlowSteps(
  steps: readonly FlowStepSpec[],
  parentStepId: string | null = null,
  laneKey: string | null = null,
  depth = 0,
): FlattenedStepEntry[] {
  const out: FlattenedStepEntry[] = [];
  for (const step of steps) {
    out.push({ step, parentStepId, laneKey, depth });
    for (const lane of getStepLanes(step)) {
      out.push(...flattenFlowSteps(lane.steps, step.id, lane.key, depth + 1));
    }
  }
  return out;
}

export function findFlowStep(
  spec: FlowSpec,
  stepId: string,
): { step: FlowStepSpec; parentStepId: string | null; laneKey: string | null } | null {
  for (const entry of flattenFlowSteps(spec.steps)) {
    if (entry.step.id === stepId) {
      return {
        step: entry.step,
        parentStepId: entry.parentStepId,
        laneKey: entry.laneKey,
      };
    }
  }
  return null;
}

export interface MagicVarRef {
  raw: string;
  root: 'trigger' | 'steps' | 'vars' | 'secrets' | 'flow' | 'item' | 'index' | 'error';
  stepId?: string;
  fieldPath: string;
}

const MAGIC_VAR_RE = /\{\{\s*([^}]+?)\s*\}\}/g;
const STEP_REF_RE = /\bsteps\.([a-zA-Z0-9_-]+)\.output(?:\.([a-zA-Z0-9_.-]+))?/g;

/** Extracts all Magic Variable references (`{{...}}`) from an input value. */
export function extractMagicVarRefs(value: unknown): MagicVarRef[] {
  const refs: MagicVarRef[] = [];
  const visit = (v: unknown) => {
    if (typeof v === 'string') {
      for (const match of v.matchAll(MAGIC_VAR_RE)) {
        const inner = (match[1] ?? '').trim();
        let matchedStep = false;
        for (const sm of inner.matchAll(STEP_REF_RE)) {
          matchedStep = true;
          refs.push({
            raw: match[0],
            root: 'steps',
            stepId: sm[1],
            fieldPath: sm[2] ?? '',
          });
        }
        if (matchedStep) continue;
        if (inner.startsWith('trigger.')) {
          refs.push({ raw: match[0], root: 'trigger', fieldPath: inner.slice('trigger.'.length) });
        } else if (inner.startsWith('vars.')) {
          refs.push({ raw: match[0], root: 'vars', fieldPath: inner.slice('vars.'.length) });
        } else if (inner.startsWith('secrets.')) {
          refs.push({ raw: match[0], root: 'secrets', fieldPath: inner.slice('secrets.'.length) });
        } else if (inner.startsWith('flow.')) {
          refs.push({ raw: match[0], root: 'flow', fieldPath: inner.slice('flow.'.length) });
        } else if (inner.startsWith('error.')) {
          refs.push({ raw: match[0], root: 'error', fieldPath: inner.slice('error.'.length) });
        } else if (inner === 'item' || inner.startsWith('item.')) {
          refs.push({ raw: match[0], root: 'item', fieldPath: inner.slice(4).replace(/^\./, '') });
        } else if (inner === 'index') {
          refs.push({ raw: match[0], root: 'index', fieldPath: '' });
        }
      }
      // Also catch bare `steps.<id>.output.*` in condition/expression ports without `{{...}}`
      if (!v.includes('{{') && v.includes('steps.')) {
        for (const sm of v.matchAll(STEP_REF_RE)) {
          refs.push({
            raw: sm[0],
            root: 'steps',
            stepId: sm[1],
            fieldPath: sm[2] ?? '',
          });
        }
      }
    } else if (Array.isArray(v)) {
      for (const item of v) visit(item);
    } else if (v && typeof v === 'object') {
      for (const child of Object.values(v)) visit(child);
    }
  };
  visit(value);
  return refs;
}

/**
 * Validates step ID uniqueness, block catalog existence (when provided),
 * and live upstream Magic Variable reference dominance.
 */
export function validateFlowSpec(
  spec: FlowSpec,
  blocksById?: ReadonlyMap<string, FlowBlockDefinition>,
): FlowValidationIssue[] {
  const issues: FlowValidationIssue[] = [];
  const allStepIds = new Set(flattenFlowSteps(spec.steps).map((e) => e.step.id));
  const declaredIds = new Set<string>();

  if (blocksById && blocksById.size > 0 && !blocksById.has(spec.trigger.use)) {
    issues.push({
      step_id: '__trigger__',
      severity: 'warning',
      message: `Unknown trigger block "${spec.trigger.use}"`,
    });
  }

  const walk = (steps: readonly FlowStepSpec[], available: ReadonlySet<string>) => {
    const scope = new Set(available);
    for (const step of steps) {
      if (declaredIds.has(step.id)) {
        issues.push({
          step_id: step.id,
          severity: 'error',
          message: `Duplicate step ID "${step.id}"`,
        });
      }
      declaredIds.add(step.id);

      if (blocksById && blocksById.size > 0 && !blocksById.has(step.use)) {
        issues.push({
          step_id: step.id,
          severity: 'warning',
          message: `Unknown action block "${step.use}"`,
        });
      }

      for (const [field, val] of Object.entries(step.with ?? {})) {
        const refs = extractMagicVarRefs(val);
        for (const ref of refs) {
          if (ref.root !== 'steps' || !ref.stepId) continue;
          if (!scope.has(ref.stepId)) {
            issues.push({
              step_id: step.id,
              field,
              expr: ref.raw,
              severity: 'error',
              message: allStepIds.has(ref.stepId)
                ? `Broken reference in "${field}": steps.${ref.stepId} runs downstream — move below "${ref.stepId}"`
                : `Unknown step reference in "${field}": steps.${ref.stepId} does not exist`,
            });
          }
        }
      }

      scope.add(step.id);
      for (const lane of getStepLanes(step)) {
        walk(lane.steps, scope);
      }
    }
  };

  walk(spec.steps, new Set());
  return issues;
}

/** Lists all upstream Magic Variables available to `targetStepId`. */
export function getUpstreamMagicVariables(
  spec: FlowSpec,
  targetStepId: string,
  blocksById: ReadonlyMap<string, FlowBlockDefinition>,
): MagicVariableGroup[] {
  const groups: MagicVariableGroup[] = [];

  const trigBlock = blocksById.get(spec.trigger.use);
  if (trigBlock && Object.keys(trigBlock.outputs ?? {}).length > 0) {
    groups.push({
      source_id: '__trigger__',
      source_label: `Trigger · ${trigBlock.name}`,
      options: Object.entries(trigBlock.outputs).map(([path, field]) => ({
        expr: `{{trigger.${path}}}`,
        label: `trigger.${path}`,
        type: field.type,
        description: field.description,
      })),
    });
  }

  if (targetStepId === '__trigger__') return groups;

  const collect = (
    steps: readonly FlowStepSpec[],
    prefixSteps: FlowStepSpec[],
  ): FlowStepSpec[] | null => {
    const seen = [...prefixSteps];
    for (const step of steps) {
      if (step.id === targetStepId) return seen;
      const nextSeen = [...seen, step];
      for (const lane of getStepLanes(step)) {
        const found = collect(lane.steps, nextSeen);
        if (found) return found;
      }
      seen.push(step);
    }
    return null;
  };

  const upstream = collect(spec.steps, []) ?? [];
  for (const s of upstream) {
    const blk = blocksById.get(s.use);
    if (!blk || !blk.outputs || Object.keys(blk.outputs).length === 0) continue;
    groups.push({
      source_id: s.id,
      source_label: `${s.name} (${s.id})`,
      options: Object.entries(blk.outputs).map(([path, field]) => ({
        expr: `{{steps.${s.id}.output.${path}}}`,
        label: `${s.id}.${path}`,
        type: field.type,
        description: field.description,
      })),
    });
  }

  groups.push({
    source_id: '__flow__',
    source_label: 'Flow Context',
    options: [
      { expr: '{{flow.project_slug}}', label: 'flow.project_slug', type: 'string' },
      { expr: '{{flow.name}}', label: 'flow.name', type: 'string' },
      { expr: '{{flow.run_id}}', label: 'flow.run_id', type: 'string' },
    ],
  });

  return groups;
}

const PROSE_FIELDS = new Set([
  'body',
  'summary',
  'title',
  'message',
  'markdown',
  'instructions',
  'reason',
  'condition',
  'branch',
  'prompt',
  'prompt_template',
  'content',
]);

/** Appends Magic Variable expr for prose/textarea fields; replaces cleanly for typed scalar fields. */
export function insertMagicVariableValue(
  currentValue: unknown,
  expr: string,
  fieldKey: string,
  widget?: FlowInputWidget,
): string {
  const cur = String(currentValue ?? '').trim();
  const isProse = widget === 'textarea' || widget === 'code' || PROSE_FIELDS.has(fieldKey);
  if (isProse && cur && !cur.includes(expr)) {
    return `${cur} ${expr}`;
  }
  return expr;
}

/** Immutably moves a top-level step from `fromIndex` to `toIndex`. */
export function reorderTopLevelSteps(
  steps: readonly FlowStepSpec[],
  fromIndex: number,
  toIndex: number,
): FlowStepSpec[] {
  if (
    fromIndex < 0 ||
    fromIndex >= steps.length ||
    toIndex < 0 ||
    toIndex >= steps.length ||
    fromIndex === toIndex
  ) {
    return [...steps];
  }
  const next = [...steps];
  const [moved] = next.splice(fromIndex, 1);
  if (moved) {
    next.splice(toIndex, 0, moved);
  }
  return next;
}

/** Filters Flows for `All` | `My Flows` | `Built-ins` + optional search query. */
export function filterFlowsByTab(
  flows: readonly FlowRecord[],
  filter: FlowListFilter,
  search = '',
): FlowRecord[] {
  const q = search.trim().toLowerCase();
  return flows.filter((f) => {
    if (filter === 'user' && f.source !== 'user') return false;
    if (filter === 'builtin' && f.source !== 'builtin' && f.source !== 'legacy_autopilot') {
      return false;
    }
    if (!q) return true;
    const haystack = [
      f.name,
      f.id,
      f.description,
      f.trigger_kind,
      ...(f.tags ?? []),
      f.toolchain ?? '',
    ]
      .join(' ')
      .toLowerCase();
    return haystack.includes(q);
  });
}

export function deriveFlowRuntime(
  spec: FlowSpec,
  blocksById: ReadonlyMap<string, FlowBlockDefinition>,
): FlowRuntime {
  const blockIds = [spec.trigger.use, ...flattenFlowSteps(spec.steps).map((e) => e.step.use)];
  const runtimes = blockIds.map((id) => blocksById.get(id)?.runtime ?? 'deterministic');
  if (runtimes.every((r) => r === 'deterministic')) return 'deterministic';
  if (
    runtimes.some((r) => r === 'hybrid') ||
    (runtimes.some((r) => r === 'agentic') && runtimes.some((r) => r === 'deterministic'))
  ) {
    return 'hybrid';
  }
  return 'agentic';
}

export function formatGraphEdgeLabel(rawLabel: string): string {
  if (!rawLabel) return '';
  if (rawLabel.startsWith('enum<') && rawLabel.endsWith('>') && rawLabel.length > 14) {
    const count = rawLabel.slice(5, -1).split('|').length;
    return `enum(${count})`;
  }
  return rawLabel.length > 16 ? `${rawLabel.slice(0, 15)}…` : rawLabel;
}

/** Computes clean, non-overlapping DAG coordinates for the State Graph view. */
export function buildFlowGraphLayout(
  spec: FlowSpec,
  blocksById: ReadonlyMap<string, FlowBlockDefinition>,
  options?: { compact?: boolean },
): FlowGraphLayout {
  const compact = Boolean(options?.compact);
  const nodeW = compact ? 196 : 216;
  const nodeH = 74;
  const gapY = 44;
  const hasBranches = spec.steps.some((s) => getStepLanes(s).length > 0);
  const baseW = compact && !hasBranches ? 306 : 480;
  const centerX = baseW / 2;

  const nodes: FlowGraphNode[] = [];
  const edges: FlowGraphEdge[] = [];

  const firstOutputType = (blockId: string, fallback: string) => {
    const blk = blocksById.get(blockId);
    const first = blk ? Object.values(blk.outputs ?? {})[0] : undefined;
    return first?.type ?? fallback;
  };

  let y = 16;
  const trigBlock = blocksById.get(spec.trigger.use);
  nodes.push({
    id: '__trigger__',
    title: trigBlock?.name ?? spec.trigger.use,
    block_id: spec.trigger.use,
    category: trigBlock?.category ?? 'core',
    runtime: trigBlock?.runtime ?? 'deterministic',
    is_trigger: true,
    x: centerX - nodeW / 2,
    y,
    width: nodeW,
    height: nodeH,
  });

  let prevId: string | null = '__trigger__';
  let prevLabel = firstOutputType(spec.trigger.use, 'Event');
  y += nodeH + gapY;
  let maxW = baseW;

  for (const step of spec.steps) {
    const blk = blocksById.get(step.use);
    nodes.push({
      id: step.id,
      title: step.name,
      block_id: step.use,
      category: blk?.category ?? 'custom',
      runtime: blk?.runtime ?? 'deterministic',
      is_trigger: false,
      x: centerX - nodeW / 2,
      y,
      width: nodeW,
      height: nodeH,
    });
    if (prevId) {
      edges.push({
        from: prevId,
        to: step.id,
        raw_label: prevLabel,
        label: formatGraphEdgeLabel(prevLabel),
      });
    }
    prevId = step.id;
    prevLabel = firstOutputType(step.use, 'ok');
    y += nodeH + gapY;

    const lanes = getStepLanes(step);
    if (lanes.length > 0) {
      const colW = nodeW + 28;
      const totalW = lanes.length * colW;
      maxW = Math.max(maxW, totalW + 32);
      const startX = Math.max(16, centerX - totalW / 2 + (colW - nodeW) / 2);
      let maxLaneY = y;

      lanes.forEach((lane, laneIdx) => {
        let ly = y + 6;
        let lanePrev = step.id;
        let laneLabel = lane.key.toUpperCase();
        for (const child of lane.steps) {
          const cb = blocksById.get(child.use);
          nodes.push({
            id: child.id,
            title: child.name,
            block_id: child.use,
            category: cb?.category ?? 'logic',
            runtime: cb?.runtime ?? 'deterministic',
            is_trigger: false,
            x: startX + laneIdx * colW,
            y: ly,
            width: nodeW,
            height: nodeH,
            lane_label: lane.label,
          });
          edges.push({
            from: lanePrev,
            to: child.id,
            raw_label: laneLabel,
            label: formatGraphEdgeLabel(laneLabel),
          });
          lanePrev = child.id;
          laneLabel = firstOutputType(child.use, 'ok');
          ly += nodeH + gapY - 6;
        }
        maxLaneY = Math.max(maxLaneY, ly);
      });

      y = maxLaneY + 10;
      prevId = null;
    }
  }

  const shiftX = maxW > baseW ? (maxW - baseW) / 2 : 0;
  if (shiftX > 0) {
    for (const n of nodes) n.x += shiftX;
  }

  return {
    width: maxW,
    height: y + 24,
    nodes,
    edges,
  };
}

/** Serializes a `FlowSpec` into canonical `bridge-flow/v1` YAML (`use:` / `with:` / `cases:` / `branches:`). */
export function serializeFlowSpecToYaml(spec: FlowSpec, projectSlug?: string): string {
  const fmtWith = (inputs: Record<string, unknown>, indent: string): string => {
    const entries = Object.entries(inputs ?? {});
    if (entries.length === 0) return `${indent}{}`;
    return entries.map(([k, v]) => `${indent}${k}: ${JSON.stringify(v)}`).join('\n');
  };

  const fmtStep = (step: FlowStepSpec, indent: string): string => {
    let out = `${indent}- id: ${step.id}\n${indent}  use: ${step.use}\n${indent}  name: ${JSON.stringify(step.name)}\n${indent}  with:\n${fmtWith(step.with, `${indent}    `)}`;
    if (step.branches && Object.keys(step.branches).length > 0) {
      out += `\n${indent}  branches:`;
      for (const [k, children] of Object.entries(step.branches)) {
        out += `\n${indent}    ${k}:`;
        for (const c of children) out += `\n${fmtStep(c, `${indent}      `)}`;
      }
    }
    if (step.cases && Object.keys(step.cases).length > 0) {
      out += `\n${indent}  cases:`;
      for (const [k, children] of Object.entries(step.cases)) {
        out += `\n${indent}    ${k}:`;
        for (const c of children) out += `\n${fmtStep(c, `${indent}      `)}`;
      }
    }
    if (step.default && step.default.length > 0) {
      out += `\n${indent}  default:`;
      for (const c of step.default) out += `\n${fmtStep(c, `${indent}    `)}`;
    }
    if (step.body && step.body.length > 0) {
      out += `\n${indent}  body:`;
      for (const c of step.body) out += `\n${fmtStep(c, `${indent}    `)}`;
    }
    if (step.try && step.try.length > 0) {
      out += `\n${indent}  try:`;
      for (const c of step.try) out += `\n${fmtStep(c, `${indent}    `)}`;
    }
    if (step.catch && step.catch.length > 0) {
      out += `\n${indent}  catch:`;
      for (const c of step.catch) out += `\n${fmtStep(c, `${indent}    `)}`;
    }
    if (step.finally && step.finally.length > 0) {
      out += `\n${indent}  finally:`;
      for (const c of step.finally) out += `\n${fmtStep(c, `${indent}    `)}`;
    }
    return out;
  };

  const lines = [
    `schema: ${spec.schema ?? 'bridge-flow/v1'}`,
    `id: ${spec.id}`,
    `version: ${JSON.stringify(spec.version ?? '1.0.0')}`,
    `name: ${JSON.stringify(spec.name)}`,
    `description: ${JSON.stringify(spec.description ?? '')}`,
    ...(projectSlug ? [`project_slug: ${projectSlug}`] : []),
    `enabled: ${spec.enabled}`,
    `source: ${spec.source}`,
    ...(spec.builtin_id ? [`builtin_id: ${spec.builtin_id}`] : []),
    ...(spec.category ? [`category: ${spec.category}`] : []),
    ...(spec.toolchain ? [`toolchain: ${spec.toolchain}`] : []),
    ...(spec.limits &&
    (spec.limits.max_runs_per_day != null ||
      spec.limits.max_daily_cost_usd != null ||
      spec.limits.cooldown_secs != null ||
      spec.limits.on_budget_exceeded != null)
      ? [
          'limits:',
          ...(spec.limits.max_runs_per_day != null
            ? [`  max_runs_per_day: ${spec.limits.max_runs_per_day}`]
            : []),
          ...(spec.limits.max_daily_cost_usd != null
            ? [`  max_daily_cost_usd: ${spec.limits.max_daily_cost_usd}`]
            : []),
          ...(spec.limits.cooldown_secs != null
            ? [`  cooldown_secs: ${spec.limits.cooldown_secs}`]
            : []),
          ...(spec.limits.on_budget_exceeded
            ? [`  on_budget_exceeded: ${spec.limits.on_budget_exceeded}`]
            : []),
        ]
      : []),
    'trigger:',
    `  use: ${spec.trigger.use}`,
    '  with:',
    fmtWith(spec.trigger.with, '    '),
    'steps:',
    ...(spec.steps.length > 0 ? spec.steps.map((s) => fmtStep(s, '  ')) : ['  []']),
  ];

  return lines.join('\n');
}

/** Generates a full 5-section `bridge-flow-{trigger,action}/v1` YAML+Markdown document. */
export function generateBlockYamlMarkdown(block: FlowBlockDefinition): string {
  if (block.markdown && block.markdown.trim().startsWith('---')) {
    return block.markdown;
  }
  const schema =
    block.kind === 'trigger' ? 'bridge-flow-trigger/v1' : 'bridge-flow-action/v1';
  const inputsEntries = Object.entries(block.inputs ?? {});
  const inputsYaml =
    inputsEntries.length === 0
      ? '  {}'
      : inputsEntries
          .map(([k, spec]) => {
            const uiLines = [
              `      widget: ${spec.ui?.widget ?? 'text'}`,
              ...(spec.ui?.supports_magic_vars ? ['      supports_magic_vars: true'] : []),
              ...(spec.ui?.placeholder
                ? [`      placeholder: ${JSON.stringify(spec.ui.placeholder)}`]
                : []),
            ];
            return [
              `  ${k}:`,
              `    type: ${spec.type}`,
              ...(spec.required ? ['    required: true'] : []),
              ...(spec.default !== undefined ? [`    default: ${JSON.stringify(spec.default)}`] : []),
              '    ui:',
              ...uiLines,
            ].join('\n');
          })
          .join('\n');

  const outputsEntries = Object.entries(block.outputs ?? {});
  const outputsYaml =
    outputsEntries.length === 0
      ? '  {}'
      : outputsEntries
          .map(([k, spec]) => `  ${k}:\n    type: ${spec.type}`)
          .join('\n');

  const detSection = `## Deterministic Binding\n\nExecuted natively by Bridge Hub via \`${block.handler}\`.\nSecrets referenced via \`{{secrets.*}}\` are injected at runtime and redacted from logs.`;
  const promptSection = `## Execution Prompt\n\nYou are executing the **${block.name}** (\`${block.id}\`) block inside Bridge Flows.\n\n1. Inspect the typed inputs provided in the execution envelope.\n2. Respect \`side_effects: ${block.side_effects}\` strictly.\n3. Return a single JSON object matching the declared \`outputs\` schema.`;
  const execSections =
    block.runtime === 'deterministic'
      ? detSection
      : block.runtime === 'hybrid'
        ? `${detSection}\n\n${promptSection}`
        : promptSection;

  const sampleWith = inputsEntries
    .slice(0, 2)
    .map(([k, s]) => `    ${k}: ${JSON.stringify(s.default ?? '')}`)
    .join('\n');
  const exampleYaml =
    block.kind === 'trigger'
      ? `\`\`\`yaml\ntrigger:\n  use: ${block.id}\n  with:\n${sampleWith || '    {}'}\n\`\`\``
      : `\`\`\`yaml\n- id: ${block.id.split('.').pop() ?? 'step'}\n  use: ${block.id}\n  with:\n${sampleWith || '    {}'}\n\`\`\``;

  return `---
schema: ${schema}
id: ${block.id}
version: ${block.version || '1.0.0'}
kind: ${block.kind}
name: ${JSON.stringify(block.name)}
description: ${JSON.stringify(block.description)}
category: ${block.category}
icon: ${block.icon || FLOW_CATEGORY_META[block.category]?.icon || 'layers'}
color: ${JSON.stringify(block.color || FLOW_CATEGORY_META[block.category]?.dark || '#38bdf8')}
runtime: ${block.runtime}
handler: ${block.handler ? JSON.stringify(block.handler) : 'null'}
side_effects: ${block.side_effects}
dry_run:
  mode: ${block.dry_run?.mode ?? ('execute_readonly' as FlowDryRunMode)}
  summary_template: ${JSON.stringify(block.dry_run?.summary_template ?? 'Execute step')}
inputs:
${inputsYaml}
outputs:
${outputsYaml}
---

## Purpose

${block.description}

${execSections}

## Dry-Run Behavior

Mode \`${block.dry_run?.mode ?? 'execute_readonly'}\`: ${block.dry_run?.summary_template ?? 'No side effects executed in dry-run mode'}.

## Error Handling

Retries transient transport errors with exponential backoff and surfaces typed errors to \`logic.try_catch\` or Replay Stepper.

## Examples

${exampleYaml}
`;
}

/** Counts Flows needing user attention (pending approval gates + failed runs) for the bottom tab badge. */
export function countNeedsYouFlows(
  runs: readonly FlowRunSummary[],
  projectSlug?: string | null,
): number {
  let count = 0;
  for (const r of runs) {
    if (projectSlug && r.project_slug !== projectSlug) continue;
    if (r.is_dry_run) continue;
    if (r.status === 'waiting_approval' || r.status === 'failed') {
      count += 1;
    }
  }
  return count;
}

export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0ms';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

export function formatFlowDurationSeconds(secs: number): string {
  if (!Number.isFinite(secs) || secs <= 0) return '0s';
  const total = Math.round(secs);
  if (total < 60) return `${total}s`;
  if (total < 3600) {
    const mins = Math.floor(total / 60);
    const rem = total % 60;
    return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  }
  const hrs = Math.floor(total / 3600);
  const mins = Math.floor((total % 3600) / 60);
  return mins > 0 ? `${hrs}h ${mins}m` : `${hrs}h`;
}

/**
 * Computes the target reorder slot index for native/web vertical drag-to-reorder.
 * Swaps smoothly whenever the dragged card's leading edge crosses a sibling slot's midpoint,
 * supporting variable-height cards (e.g. expanded branch blocks) without oscillation.
 */
export function computeDragTargetIndex(
  fromIndex: number,
  translationY: number,
  itemHeights: readonly number[],
  gap = 12,
): number {
  const n = itemHeights.length;
  if (n <= 1) return 0;
  const clampedFrom = Math.max(0, Math.min(Math.trunc(fromIndex), n - 1));
  if (!Number.isFinite(translationY) || translationY === 0) return clampedFrom;

  const safeGap = Number.isFinite(gap) && gap >= 0 ? gap : 12;
  const heights: number[] = new Array(n);
  const starts: number[] = new Array(n);
  const centers: number[] = new Array(n);

  let cursor = 0;
  for (let i = 0; i < n; i += 1) {
    const h = Number.isFinite(itemHeights[i]) && itemHeights[i] > 0 ? itemHeights[i] : 84;
    heights[i] = h;
    starts[i] = cursor;
    centers[i] = cursor + h / 2;
    cursor += h + safeGap;
  }

  let target = clampedFrom;
  if (translationY > 0) {
    const draggedBottom = starts[clampedFrom] + heights[clampedFrom] + translationY;
    while (target < n - 1 && draggedBottom > centers[target + 1]) {
      target += 1;
    }
  } else {
    const draggedTop = starts[clampedFrom] + translationY;
    while (target > 0 && draggedTop < centers[target - 1]) {
      target -= 1;
    }
  }
  return target;
}

export interface FormattedFlowBudget {
  hasLimits: boolean;
  status: FlowBudgetStatus;
  tone: 'neutral' | 'success' | 'warning' | 'danger';
  runsLabel: string | null;
  costLabel: string | null;
  cooldownLabel: string | null;
  compactLabel: string;
  runsRatio: number;
  costRatio: number;
  isCoolingDown: boolean;
}

/** Formats per-Flow daily run/cost budgets and cooldown state into UI-ready labels & tones. */
export function formatFlowBudgetSummary(
  limits?: FlowLimits | null,
  usage?: FlowUsageSummary | null,
): FormattedFlowBudget {
  const maxRuns = limits?.max_runs_per_day ?? usage?.max_runs_per_day ?? null;
  const maxCost = limits?.max_daily_cost_usd ?? usage?.max_daily_cost_usd ?? null;
  const cooldownSecs = limits?.cooldown_secs ?? usage?.cooldown_secs ?? null;

  const runsToday = usage?.runs_today ?? 0;
  const costToday = usage?.cost_today_usd ?? 0;
  const cooldownRemaining = usage?.cooldown_remaining_secs ?? 0;
  const isCoolingDown = cooldownRemaining > 0;

  const hasLimits =
    (maxRuns !== null && maxRuns > 0) ||
    (maxCost !== null && maxCost > 0) ||
    (cooldownSecs !== null && cooldownSecs > 0);

  const runsRatio = maxRuns && maxRuns > 0 ? runsToday / maxRuns : 0;
  const costRatio = maxCost && maxCost > 0 ? costToday / maxCost : 0;
  const maxRatio = Math.max(runsRatio, costRatio);

  let status: FlowBudgetStatus = usage?.budget_status ?? 'ok';
  if (maxRatio >= 1) {
    status = 'exceeded';
  } else if (maxRatio >= 0.8 && status === 'ok') {
    status = 'warning';
  }

  const runsLabel =
    maxRuns && maxRuns > 0 ? `${runsToday}/${maxRuns} runs` : runsToday > 0 ? `${runsToday} runs today` : null;
  const costLabel =
    maxCost && maxCost > 0
      ? `$${costToday.toFixed(2)}/$${maxCost.toFixed(2)}`
      : costToday > 0
        ? `$${costToday.toFixed(2)} today`
        : null;
  const cooldownLabel = isCoolingDown
    ? `Cooldown ${formatFlowDurationSeconds(cooldownRemaining)}`
    : cooldownSecs && cooldownSecs > 0
      ? `${formatFlowDurationSeconds(cooldownSecs)} cooldown`
      : null;

  const tone: FormattedFlowBudget['tone'] =
    status === 'exceeded'
      ? 'danger'
      : status === 'warning' || isCoolingDown
        ? 'warning'
        : hasLimits
          ? 'success'
          : 'neutral';

  const parts: string[] = [];
  if (runsLabel) parts.push(runsLabel);
  if (costLabel) parts.push(costLabel);
  if (isCoolingDown && cooldownLabel) parts.push(cooldownLabel);
  else if (parts.length === 0 && cooldownLabel) parts.push(cooldownLabel);

  const compactLabel =
    status === 'exceeded'
      ? `Budget cap · ${parts.slice(0, 2).join(' · ') || 'Exceeded'}`
      : parts.length > 0
        ? parts.join(' · ')
        : 'No limits';

  return {
    hasLimits,
    status,
    tone,
    runsLabel,
    costLabel,
    cooldownLabel,
    compactLabel,
    runsRatio,
    costRatio,
    isCoolingDown,
  };
}

/** Concise human-readable summary of a historical trigger event for "Dry Run w/ Last Event". */
export function formatLastEventSummary(event?: FlowLastTriggerEvent | null): string | null {
  if (!event || !event.run_id) return null;
  const payload = event.payload ?? {};
  const pr = payload.pr as Record<string, unknown> | undefined;
  const prNum = pr?.number ?? payload.pr_number;
  const branch = payload.branch ?? (pr?.head_branch as string | undefined);
  const channel = payload.channel as string | undefined;
  const detail =
    prNum !== undefined && prNum !== null
      ? `PR #${String(prNum)}`
      : typeof branch === 'string' && branch
        ? branch
        : typeof channel === 'string' && channel
          ? `#${channel.replace(/^#/, '')}`
          : event.trigger_id || event.run_id;
  return `${detail} · ${event.run_id}`;
}

export type FlowCopilotDrawerDetent = 'collapsed' | 'half' | 'expanded';

export interface CopilotDrawerBounds {
  tabBarClearance: number;
  headerHeight: number;
  collapsedHeight: number;
  minOpenHeight: number;
  halfHeight: number;
  maxHeight: number;
}

/**
 * Computes systemic scroll bottom clearance for screens inside `<TabScreenFrame>` so the last
 * card always scrolls completely clear above the bottom tab bar on every platform:
 * - Desktop Web (left rail): `0`
 * - iOS (NativeTabs floating Liquid Glass pill top rim at ~84pt): `Math.max(safeBottom, 20) + 84`
 * - Android native bottom tabs: `safeBottom + 76`
 * - Mobile Web (non-overlapping flex sibling tab bar): `24`
 */
export function computeTabBarBottomInset(
  platform: string,
  safeAreaBottom: number,
  isDesktop = false,
): number {
  if (isDesktop) return 0;
  const safeBottom =
    Number.isFinite(safeAreaBottom) && safeAreaBottom > 0 ? Math.round(safeAreaBottom) : 0;
  if (platform === 'ios') {
    return Math.max(safeBottom, 20) + 84;
  }
  if (platform === 'android') {
    return safeBottom + 76;
  }
  return 24;
}

/**
 * Computes bottom clearance needed so the minimized Co-pilot drawer header sits
 * cleanly ABOVE the floating iOS 26 Liquid Glass tab bar (~84pt from screen bottom)
 * while the drawer skirt extends smoothly to `bottom: 0` behind the glass.
 */
export function computeCopilotTabBarClearance(platform: string, bottomInset: number): number {
  const safeInset = Number.isFinite(bottomInset) && bottomInset > 0 ? Math.round(bottomInset) : 0;
  if (platform === 'ios') {
    return Math.max(safeInset + 54, 88);
  }
  if (platform === 'android') {
    return Math.max(safeInset, 12);
  }
  // On Mobile Web, `(tabs)/_layout.web.tsx` renders the bottom bar as a non-overlapping flex sibling.
  return 0;
}

/**
 * Computes deterministic vertical heights for the persistent resizable Co-pilot drawer:
 * `collapsedHeight < minOpenHeight <= halfHeight <= maxHeight`.
 */
export function computeCopilotDrawerBounds(
  containerHeight: number,
  tabBarClearance: number,
  headerHeight = 60,
): CopilotDrawerBounds {
  const safeContainer =
    Number.isFinite(containerHeight) && containerHeight > 0 ? Math.round(containerHeight) : 760;
  const safeClearance =
    Number.isFinite(tabBarClearance) && tabBarClearance >= 0 ? Math.round(tabBarClearance) : 0;
  const safeHeader =
    Number.isFinite(headerHeight) && headerHeight >= 44 ? Math.round(headerHeight) : 60;

  const collapsedHeight = safeClearance + safeHeader;
  const idealMax = Math.min(Math.round(safeContainer * 0.86), safeContainer - 24);
  const maxHeight = Math.max(collapsedHeight + 160, idealMax);
  const idealHalf = Math.round(safeContainer * 0.52);
  const halfHeight = Math.max(
    collapsedHeight + 120,
    Math.min(idealHalf, Math.max(collapsedHeight + 120, maxHeight - 48)),
  );
  const minOpenHeight = Math.max(
    collapsedHeight + 96,
    Math.min(collapsedHeight + 120, halfHeight),
  );

  return {
    tabBarClearance: safeClearance,
    headerHeight: safeHeader,
    collapsedHeight,
    minOpenHeight,
    halfHeight,
    maxHeight,
  };
}

/** Clamps a dragged drawer height between its collapsed resting cap and max expanded height. */
export function clampCopilotDrawerHeight(
  height: number,
  bounds: Pick<CopilotDrawerBounds, 'collapsedHeight' | 'maxHeight'>,
): number {
  if (!Number.isFinite(height)) return bounds.collapsedHeight;
  return Math.max(bounds.collapsedHeight, Math.min(bounds.maxHeight, Math.round(height)));
}

/**
 * Resolves the resting height and semantic detent after a drag/flick gesture.
 * - Fast vertical flicks (`|velocityY| > 520` px/s, negative = up, positive = down) snap between detents.
 * - Gentle drags allow free custom resizing between `minOpenHeight..maxHeight` with subtle 28pt
 *   magnetic detents around `halfHeight` and `maxHeight`, and collapse cleanly near the bottom.
 */
export function resolveCopilotDrawerSnap(
  currentHeight: number,
  velocityY: number,
  bounds: CopilotDrawerBounds,
): { detent: FlowCopilotDrawerDetent; height: number } {
  const h = clampCopilotDrawerHeight(currentHeight, bounds);
  const v = Number.isFinite(velocityY) ? velocityY : 0;

  if (v < -520) {
    if (h >= bounds.halfHeight - 24 || v < -1300) {
      return { detent: 'expanded', height: bounds.maxHeight };
    }
    return { detent: 'half', height: bounds.halfHeight };
  }

  if (v > 520) {
    if (h <= bounds.halfHeight + 24 || v > 1300) {
      return { detent: 'collapsed', height: bounds.collapsedHeight };
    }
    return { detent: 'half', height: bounds.halfHeight };
  }

  const collapseCutoff =
    bounds.collapsedHeight + Math.min(64, (bounds.minOpenHeight - bounds.collapsedHeight) * 0.65);
  if (h <= collapseCutoff) {
    return { detent: 'collapsed', height: bounds.collapsedHeight };
  }

  if (Math.abs(h - bounds.maxHeight) <= 28) {
    return { detent: 'expanded', height: bounds.maxHeight };
  }
  if (Math.abs(h - bounds.halfHeight) <= 28) {
    return { detent: 'half', height: bounds.halfHeight };
  }

  const customHeight = Math.max(bounds.minOpenHeight, Math.min(bounds.maxHeight, h));
  const midpoint = (bounds.halfHeight + bounds.maxHeight) / 2;
  return {
    detent: customHeight >= midpoint ? 'expanded' : 'half',
    height: customHeight,
  };
}
