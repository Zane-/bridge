import * as Linking from 'expo-linking';
import { useFocusEffect, useLocalSearchParams } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AppState, Platform } from 'react-native';

import { TabScreenFrame } from '@/components/tab-screen-frame';
import {
  parseBridgeUrl,
  parseFlowDeepLinkInputs,
  type BridgeFlowLinkTarget,
} from '@/lib/bridge-links';
import { consumePendingFlowIntentUrl } from '@/lib/flow-intents';
import { FlowsScreen } from '@/screens/flows-screen';

interface ParsedFlowLaunch {
  initialFlowId?: string;
  initialRunId?: string;
  autoRun?: boolean;
  autoDryRun?: boolean;
  initialProjectSlug?: string;
  initialRunInputs?: Record<string, unknown>;
  launchSource?: string;
  signature: string;
}

interface ActiveFlowLaunch extends ParsedFlowLaunch {
  deepLinkNonce: number;
}

const DUPLICATE_LAUNCH_WINDOW_MS = 5000;

function firstParam(raw: string | string[] | undefined): string | undefined {
  if (Array.isArray(raw)) return raw[0]?.trim() || undefined;
  return typeof raw === 'string' ? raw.trim() || undefined : undefined;
}

function parseBoolFlag(raw: string | undefined): boolean | undefined {
  if (!raw) return undefined;
  const norm = raw.trim().toLowerCase();
  if (norm === '1' || norm === 'true' || norm === 'yes' || norm === 'on') return true;
  if (norm === '0' || norm === 'false' || norm === 'no' || norm === 'off') return false;
  return undefined;
}

function computeLaunchSignature(launch: Omit<ParsedFlowLaunch, 'signature'>): string {
  const inputsKey = launch.initialRunInputs ? JSON.stringify(launch.initialRunInputs) : '';
  return [
    launch.initialFlowId ?? '',
    launch.initialRunId ?? '',
    launch.initialProjectSlug ?? '',
    launch.autoRun ? '1' : '0',
    launch.autoDryRun ? '1' : '0',
    inputsKey,
    launch.launchSource ?? '',
  ].join('|');
}

function launchFromTarget(target: BridgeFlowLinkTarget): ParsedFlowLaunch | null {
  const base: Omit<ParsedFlowLaunch, 'signature'> = {
    ...(target.flowId ? { initialFlowId: target.flowId } : {}),
    ...(target.runId ? { initialRunId: target.runId } : {}),
    ...(target.autoRun !== undefined
      ? { autoRun: target.autoRun }
      : target.action === 'run'
        ? { autoRun: true }
        : {}),
    ...(target.dryRun !== undefined ? { autoDryRun: target.dryRun } : {}),
    ...(target.projectSlug ? { initialProjectSlug: target.projectSlug } : {}),
    ...(target.inputs ? { initialRunInputs: target.inputs } : {}),
    ...(target.source ? { launchSource: target.source } : {}),
  };

  if (
    !base.initialFlowId &&
    !base.initialRunId &&
    !base.initialProjectSlug &&
    base.autoRun === undefined &&
    base.autoDryRun === undefined &&
    !base.initialRunInputs &&
    !base.launchSource
  ) {
    return null;
  }

  return {
    ...base,
    signature: computeLaunchSignature(base),
  };
}

export default function FlowsRoute() {
  const params = useLocalSearchParams<{
    flowId?: string | string[];
    runId?: string | string[];
    autoRun?: string | string[];
    dryRun?: string | string[];
    project?: string | string[];
    inputs?: string | string[];
    note?: string | string[];
    source?: string | string[];
  }>();

  const flowIdParam = firstParam(params.flowId);
  const runIdParam = firstParam(params.runId);
  const autoRunParam = parseBoolFlag(firstParam(params.autoRun));
  const dryRunParam = parseBoolFlag(firstParam(params.dryRun));
  const projectParam = firstParam(params.project);
  const rawInputsParam = firstParam(params.inputs);
  const rawNoteParam = firstParam(params.note);
  const sourceParam = firstParam(params.source);

  const routeLaunch = useMemo<ParsedFlowLaunch | null>(() => {
    const initialRunInputs = parseFlowDeepLinkInputs(rawInputsParam, rawNoteParam);
    const base: Omit<ParsedFlowLaunch, 'signature'> = {
      ...(flowIdParam ? { initialFlowId: flowIdParam } : {}),
      ...(runIdParam ? { initialRunId: runIdParam } : {}),
      ...(autoRunParam !== undefined ? { autoRun: autoRunParam } : {}),
      ...(dryRunParam !== undefined ? { autoDryRun: dryRunParam } : {}),
      ...(projectParam ? { initialProjectSlug: projectParam } : {}),
      ...(initialRunInputs ? { initialRunInputs } : {}),
      ...(sourceParam ? { launchSource: sourceParam } : {}),
    };

    if (
      !base.initialFlowId &&
      !base.initialRunId &&
      !base.initialProjectSlug &&
      base.autoRun === undefined &&
      base.autoDryRun === undefined &&
      !base.initialRunInputs &&
      !base.launchSource
    ) {
      return null;
    }

    return {
      ...base,
      signature: computeLaunchSignature(base),
    };
  }, [
    flowIdParam,
    runIdParam,
    autoRunParam,
    dryRunParam,
    projectParam,
    rawInputsParam,
    rawNoteParam,
    sourceParam,
  ]);

  const [routeNonce, setRouteNonce] = useState<number>(() => (routeLaunch ? 1 : 0));
  const [overrideLaunch, setOverrideLaunch] = useState<ActiveFlowLaunch | null>(null);

  const initialRouteRenderedRef = useRef<string | null>(routeLaunch?.signature ?? null);
  const lastDeliveredRef = useRef<{ sig: string; at: number } | null>(
    routeLaunch ? { sig: routeLaunch.signature, at: Date.now() } : null,
  );
  const nextNonceRef = useRef<number>(routeLaunch ? 2 : 1);

  const applyExternalUrl = useCallback((rawUrl: string | null) => {
    if (!rawUrl) return;
    const parsed = parseBridgeUrl(rawUrl);
    if (!parsed || parsed.kind !== 'flow') return;
    const launch = launchFromTarget(parsed);
    if (!launch) return;

    const now = Date.now();
    const prev = lastDeliveredRef.current;
    if (prev && prev.sig === launch.signature && now - prev.at < DUPLICATE_LAUNCH_WINDOW_MS) {
      return;
    }

    const nonce = nextNonceRef.current++;
    lastDeliveredRef.current = { sig: launch.signature, at: now };
    setOverrideLaunch({ ...launch, deepLinkNonce: nonce });
  }, []);

  const drainPendingNativeIntent = useCallback(() => {
    const pendingUrl = consumePendingFlowIntentUrl();
    if (pendingUrl) {
      applyExternalUrl(pendingUrl);
    }
  }, [applyExternalUrl]);

  useEffect(() => {
    if (!routeLaunch) return;

    if (initialRouteRenderedRef.current === routeLaunch.signature) {
      initialRouteRenderedRef.current = null;
      return;
    }

    const now = Date.now();
    const prev = lastDeliveredRef.current;
    if (prev && prev.sig === routeLaunch.signature && now - prev.at < DUPLICATE_LAUNCH_WINDOW_MS) {
      return;
    }

    const nonce = nextNonceRef.current++;
    lastDeliveredRef.current = { sig: routeLaunch.signature, at: now };
    setOverrideLaunch(null);
    setRouteNonce(nonce);
  }, [routeLaunch]);

  useFocusEffect(
    useCallback(() => {
      drainPendingNativeIntent();
    }, [drainPendingNativeIntent]),
  );

  useEffect(() => {
    if (Platform.OS === 'web') return undefined;

    drainPendingNativeIntent();

    const appStateSub = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        drainPendingNativeIntent();
      }
    });

    const urlSub = Linking.addEventListener('url', ({ url }) => {
      applyExternalUrl(url);
    });

    return () => {
      appStateSub.remove();
      urlSub.remove();
    };
  }, [applyExternalUrl, drainPendingNativeIntent]);

  const effectiveLaunch: ActiveFlowLaunch | null =
    overrideLaunch ?? (routeLaunch ? { ...routeLaunch, deepLinkNonce: routeNonce } : null);

  return (
    <TabScreenFrame>
      <FlowsScreen
        initialFlowId={effectiveLaunch?.initialFlowId}
        initialRunId={effectiveLaunch?.initialRunId}
        autoRun={effectiveLaunch?.autoRun}
        autoDryRun={effectiveLaunch?.autoDryRun}
        initialProjectSlug={effectiveLaunch?.initialProjectSlug}
        initialRunInputs={effectiveLaunch?.initialRunInputs}
        launchSource={effectiveLaunch?.launchSource}
        deepLinkNonce={effectiveLaunch?.deepLinkNonce}
      />
    </TabScreenFrame>
  );
}
