import { requireOptionalNativeModule } from 'expo-modules-core';
import { Platform } from 'react-native';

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

interface BridgeFlowIntentsNativeModule {
  isSupported?: () => boolean;
  syncFlows: (flowsJson: string) => Promise<number>;
  consumePendingLaunchUrl?: () => string | null;
}

const MAX_SYNCED_INTENT_FLOWS = 200;

const nativeModule =
  Platform.OS === 'ios'
    ? requireOptionalNativeModule<BridgeFlowIntentsNativeModule>('BridgeFlowIntents')
    : null;

let lastSyncedCatalogJson: string | null = null;

function isFlowRecordInput(item: FlowRecord | FlowIntentCatalogItem): item is FlowRecord {
  return 'project_slug' in item || 'trigger_kind' in item || 'spec' in item;
}

function isManualTriggerKind(triggerKind: string | undefined): boolean {
  if (!triggerKind) return false;
  const lower = triggerKind.toLowerCase();
  return lower === 'core.manual' || lower === 'manual' || lower.endsWith('.manual');
}

/**
 * Normalizes and prioritizes Flows for Apple Shortcuts / Siri / Spotlight indexing.
 * Enabled manual Flows are prioritized first, followed by other enabled Flows.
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

/**
 * Returns true when running on iOS 16+ with the compiled native `BridgeFlowIntents` module.
 */
export function isNativeFlowIntentsSupported(): boolean {
  if (Platform.OS !== 'ios' || !nativeModule) return false;
  try {
    return typeof nativeModule.isSupported === 'function' ? Boolean(nativeModule.isSupported()) : true;
  } catch {
    return false;
  }
}

/**
 * Syncs the current project's Flows catalog to the native iOS `BridgeFlowIntents` module so
 * Apple Shortcuts, Siri, Spotlight, and Action Button immediately expose Flows by name.
 */
export async function syncFlowsToAppIntents(
  flows: ReadonlyArray<FlowRecord | FlowIntentCatalogItem>,
): Promise<number> {
  if (!nativeModule || !isNativeFlowIntentsSupported()) return 0;

  const catalog = prepareFlowsForAppIntents(flows);
  const serialized = JSON.stringify(catalog);
  if (serialized === lastSyncedCatalogJson) {
    return catalog.length;
  }

  try {
    const count = await nativeModule.syncFlows(serialized);
    lastSyncedCatalogJson = serialized;
    return typeof count === 'number' && Number.isFinite(count) ? count : catalog.length;
  } catch {
    return 0;
  }
}

/**
 * Consumes and clears any pending `bridge://flows/...` URL stashed by `RunBridgeFlowIntent` or
 * `OpenBridgeFlowsIntent` when Bridge is launched from Siri, Shortcuts, or Action Button.
 */
export function consumePendingFlowIntentUrl(): string | null {
  if (!nativeModule || typeof nativeModule.consumePendingLaunchUrl !== 'function') {
    return null;
  }
  try {
    const pending = nativeModule.consumePendingLaunchUrl();
    if (typeof pending !== 'string') return null;
    const trimmed = pending.trim();
    return trimmed.length > 0 ? trimmed : null;
  } catch {
    return null;
  }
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
