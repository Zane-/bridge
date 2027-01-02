import type { FlowRecord } from '@/types/flows';

export interface FlowIntentCatalogItem {
  id: string;
  name: string;
  description?: string;
  projectSlug?: string;
  triggerKind?: string;
}

export interface FlowShortcutUrlOptions {
  flowId: string;
  projectSlug?: string;
  dryRun?: boolean;
  autoRun?: boolean;
  inputs?: Record<string, unknown> | string;
  source?: string;
}

const MAX_SYNCED_INTENT_FLOWS = 200;

function isFlowRecordInput(item: FlowRecord | FlowIntentCatalogItem): item is FlowRecord {
  return 'project_slug' in item || 'trigger_kind' in item || 'spec' in item;
}

function isManualTriggerKind(triggerKind: string | undefined): boolean {
  if (!triggerKind) return false;
  const lower = triggerKind.toLowerCase();
  return lower === 'core.manual' || lower === 'manual' || lower.endsWith('.manual');
}

/**
 * Normalizes and prioritizes Flows for AppIntents catalog syncing (pure helper shared for tests).
 */
export function prepareFlowsForAppIntents(
  flows: ReadonlyArray<FlowRecord | FlowIntentCatalogItem>,
): FlowIntentCatalogItem[] {
  const seen = new Set<string>();
  const manual: FlowIntentCatalogItem[] = [];
  const other: FlowIntentCatalogItem[] = [];

  for (const raw of flows) {
    if (isFlowRecordInput(raw) && raw.enabled === false) {
      continue;
    }
    const id = raw.id.trim();
    const name = raw.name.trim();
    if (!id || !name || seen.has(id)) continue;
    seen.add(id);

    const projectSlug = (
      isFlowRecordInput(raw) ? raw.project_slug : raw.projectSlug
    )?.trim();
    const triggerKind = (
      isFlowRecordInput(raw) ? raw.trigger_kind || raw.spec?.trigger?.use : raw.triggerKind
    )?.trim();
    const description = raw.description?.trim();

    const normalized: FlowIntentCatalogItem = {
      id,
      name,
      ...(description ? { description } : {}),
      ...(projectSlug ? { projectSlug } : {}),
      ...(triggerKind ? { triggerKind } : {}),
    };

    if (isManualTriggerKind(triggerKind)) {
      manual.push(normalized);
    } else {
      other.push(normalized);
    }
  }

  return [...manual, ...other].slice(0, MAX_SYNCED_INTENT_FLOWS);
}

/** Native AppIntents are iOS-only; Web returns false cleanly. */
export function isNativeFlowIntentsSupported(): boolean {
  return false;
}

/** Web no-op for syncing Flows to iOS AppIntents. */
export async function syncFlowsToAppIntents(
  _flows: ReadonlyArray<FlowRecord | FlowIntentCatalogItem>,
): Promise<number> {
  return 0;
}

/** Web no-op for consuming pending native AppIntent launch URLs. */
export function consumePendingFlowIntentUrl(): string | null {
  return null;
}

/**
 * Formats a canonical Apple Shortcuts / deep-link URL (`bridge://flows/<id>/run?...`)
 * ready for copy-to-clipboard, Siri Shortcuts, NFC tags, or Raycast/macOS launchers.
 */
export function buildFlowShortcutUrl(options: FlowShortcutUrlOptions): string {
  const flowId = options.flowId.trim();
  if (!flowId) return 'bridge://flows';

  const encodedId = encodeURIComponent(flowId);
  const entries: [string, string][] = [];

  const projectSlug = options.projectSlug?.trim();
  if (projectSlug) {
    entries.push(['project', projectSlug]);
  }

  const autoRun = options.autoRun !== undefined ? options.autoRun : true;
  entries.push(['autoRun', autoRun ? '1' : '0']);

  const dryRun = options.dryRun !== undefined ? options.dryRun : false;
  entries.push(['dryRun', dryRun ? '1' : '0']);

  if (typeof options.inputs === 'string') {
    const trimmed = options.inputs.trim();
    if (trimmed) entries.push(['inputs', trimmed]);
  } else if (options.inputs && typeof options.inputs === 'object') {
    if (Object.keys(options.inputs).length > 0) {
      entries.push(['inputs', JSON.stringify(options.inputs)]);
    }
  }

  const source = options.source?.trim();
  if (source) {
    entries.push(['source', source]);
  }

  const qs = entries
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`)
    .join('&');
  return `bridge://flows/${encodedId}/run?${qs}`;
}
