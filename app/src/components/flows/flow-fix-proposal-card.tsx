import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import {
  buildProposalRunVerdict,
  type EmbeddedFlowProposalRef,
  formatShortRunId,
  getProposalStatusMeta,
  mergeEmbeddedAndHydratedProposal,
  type ProposalPatchDiffKind,
  summarizeProposalPatchOps,
} from '@/lib/flow-proposals';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  FlowFixProposal,
  FlowFixProposalActionResult,
  FlowRunDetail,
} from '@/types/flows';

export interface FlowFixProposalCardProps {
  embedded: EmbeddedFlowProposalRef;
  onDryRunProposal?: (proposalId: string) => Promise<FlowFixProposalActionResult>;
  onApplyProposal?: (proposalId: string) => Promise<FlowFixProposalActionResult>;
  onInspectRun?: (runId: string, flowId?: string) => void;
}

const DEFAULT_VISIBLE_PATCH_ROWS = 5;

export const FlowFixProposalCard = React.memo(function FlowFixProposalCard({
  embedded,
  onDryRunProposal,
  onApplyProposal,
  onInspectRun,
}: FlowFixProposalCardProps) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const { flowsApi, flowsRevision, bumpFlowsRevision, showToast } = useBridgeStore();

  const [hydratedProposal, setHydratedProposal] = useState<FlowFixProposal | null>(null);
  const [hydrating, setHydrating] = useState(false);
  const [busyAction, setBusyAction] = useState<'dry_run' | 'apply' | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [dryRunDetail, setDryRunDetail] = useState<FlowRunDetail | null>(null);
  const [appliedRunDetail, setAppliedRunDetail] = useState<FlowRunDetail | null>(null);
  const [showAllPatchOps, setShowAllPatchOps] = useState(false);

  const mutationVersionRef = useRef(0);
  const hasHydratedOnceRef = useRef(false);
  const lastProposalIdRef = useRef(embedded.id);

  useEffect(() => {
    if (lastProposalIdRef.current !== embedded.id) {
      lastProposalIdRef.current = embedded.id;
      hasHydratedOnceRef.current = false;
      setHydratedProposal(null);
      setDryRunDetail(null);
      setAppliedRunDetail(null);
      setActionError(null);
      setShowAllPatchOps(false);
    }
  }, [embedded.id]);

  // Hydrate live status on mount and whenever SSE bumps flowsRevision (e.g. flow_proposal_updated),
  // so reopening a thread always reflects the latest Dry-Run / Applied state.
  useEffect(() => {
    let cancelled = false;
    const versionAtStart = mutationVersionRef.current;
    const needsInitialPatchDetails = !embedded.ops || embedded.ops.length === 0;
    if (needsInitialPatchDetails && !hasHydratedOnceRef.current) {
      setHydrating(true);
    }

    void flowsApi
      .getFixProposal(embedded.id)
      .then((fresh) => {
        if (cancelled || mutationVersionRef.current !== versionAtStart) return;
        hasHydratedOnceRef.current = true;
        setHydratedProposal(fresh);
      })
      .catch(() => {
        // Keep embedded snapshot silently if proposal endpoint is unreachable or older hub.
      })
      .finally(() => {
        if (!cancelled) {
          setHydrating(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [embedded.id, embedded.ops, flowsApi, flowsRevision]);

  const proposal = useMemo(
    () => mergeEmbeddedAndHydratedProposal(embedded, hydratedProposal),
    [embedded, hydratedProposal],
  );

  const statusMeta = useMemo(
    () => getProposalStatusMeta(proposal.status),
    [proposal.status],
  );

  const patchSummaries = useMemo(
    () => summarizeProposalPatchOps(proposal.ops),
    [proposal.ops],
  );

  const visiblePatchSummaries = showAllPatchOps
    ? patchSummaries
    : patchSummaries.slice(0, DEFAULT_VISIBLE_PATCH_ROWS);
  const hiddenPatchCount = Math.max(0, patchSummaries.length - visiblePatchSummaries.length);

  const inspectRun = useCallback(
    (runId: string) => {
      if (!runId) return;
      if (onInspectRun) {
        onInspectRun(runId, proposal.flow_id || undefined);
        return;
      }
      const params = new URLSearchParams({ runId });
      if (proposal.flow_id) {
        params.set('flowId', proposal.flow_id);
      }
      router.push(`/(tabs)/flows?${params.toString()}` as never);
    },
    [onInspectRun, proposal.flow_id, router],
  );

  const handleDryRun = useCallback(async () => {
    if (busyAction !== null) return;
    setBusyAction('dry_run');
    setActionError(null);
    mutationVersionRef.current += 1;
    try {
      const result = onDryRunProposal
        ? await onDryRunProposal(proposal.id)
        : await flowsApi.dryRunFixProposal(proposal.id);
      setHydratedProposal(result.proposal);
      if (result.run) {
        setDryRunDetail(result.run);
      }
      if (!onDryRunProposal) {
        bumpFlowsRevision();
        const passed = result.proposal.status === 'dry_run_passed';
        showToast(
          passed ? 'Fix dry-run passed' : 'Fix dry-run finished with issues',
          passed ? 'success' : 'warning',
        );
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to dry-run fix proposal';
      setActionError(message);
      showToast(message, 'danger');
    } finally {
      setBusyAction(null);
    }
  }, [bumpFlowsRevision, busyAction, flowsApi, onDryRunProposal, proposal.id, showToast]);

  const handleApply = useCallback(async () => {
    if (busyAction !== null) return;
    setBusyAction('apply');
    setActionError(null);
    mutationVersionRef.current += 1;
    try {
      const result = onApplyProposal
        ? await onApplyProposal(proposal.id)
        : await flowsApi.applyFixProposal(proposal.id);
      setHydratedProposal(result.proposal);
      if (result.run) {
        setAppliedRunDetail(result.run);
      }
      if (!onApplyProposal) {
        bumpFlowsRevision();
        showToast('Fix applied & flow replayed', 'success');
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to apply fix proposal';
      setActionError(message);
      showToast(message, 'danger');
    } finally {
      setBusyAction(null);
    }
  }, [bumpFlowsRevision, busyAction, flowsApi, onApplyProposal, proposal.id, showToast]);

  const cardAccentColor =
    proposal.status === 'applied' || proposal.status === 'dry_run_passed'
      ? colors.success
      : proposal.status === 'dry_run_failed'
        ? colors.danger
        : proposal.status === 'dismissed'
          ? colors.border
          : colors.accent;

  const cardBorderColor =
    proposal.status === 'applied' || proposal.status === 'dry_run_passed'
      ? colors.successBorder
      : proposal.status === 'dry_run_failed'
        ? colors.dangerBorder
        : proposal.status === 'dismissed'
          ? colors.border
          : colors.accentBorder;

  const resolveDiffPalette = (kind: ProposalPatchDiffKind) => {
    switch (kind) {
      case 'add':
        return { bg: colors.successSoft, border: colors.successBorder, fg: colors.success };
      case 'remove':
        return { bg: colors.dangerSoft, border: colors.dangerBorder, fg: colors.danger };
      case 'update':
        return { bg: colors.warningSoft, border: colors.warningBorder, fg: colors.warning };
      case 'move':
      case 'meta':
      default:
        return { bg: colors.accentSoft, border: colors.accentBorder, fg: colors.accent };
    }
  };

  const resolveResultPalette = (tone: 'success' | 'danger' | 'warning' | 'neutral') => {
    switch (tone) {
      case 'success':
        return { bg: colors.successSoft, border: colors.successBorder, fg: colors.success };
      case 'danger':
        return { bg: colors.dangerSoft, border: colors.dangerBorder, fg: colors.danger };
      case 'warning':
        return { bg: colors.warningSoft, border: colors.warningBorder, fg: colors.warning };
      case 'neutral':
      default:
        return { bg: colors.neutralSoft, border: colors.neutralBorder, fg: colors.textSecondary };
    }
  };

  const dryRunId = dryRunDetail?.run.id || proposal.dry_run_id || null;
  const appliedRunId = appliedRunDetail?.run.id || proposal.applied_run_id || null;

  const hasDryRunResult = Boolean(
    dryRunDetail ||
      dryRunId ||
      proposal.dry_run_summary ||
      proposal.status === 'dry_run_passed' ||
      proposal.status === 'dry_run_failed',
  );
  const dryRunVerdict = useMemo(
    () =>
      hasDryRunResult
        ? buildProposalRunVerdict({
            mode: 'dry_run',
            status: proposal.status,
            detail: dryRunDetail,
            summaryText: proposal.dry_run_summary,
          })
        : null,
    [dryRunDetail, hasDryRunResult, proposal.dry_run_summary, proposal.status],
  );

  const hasAppliedResult = Boolean(
    proposal.status === 'applied' || appliedRunId || appliedRunDetail,
  );
  const appliedVerdict = useMemo(
    () =>
      hasAppliedResult
        ? buildProposalRunVerdict({
            mode: 'apply',
            status: proposal.status,
            detail: appliedRunDetail,
            summaryText: proposal.failed_step_id
              ? `Patched flow and replayed from ${proposal.failed_step_id}`
              : 'Patched flow and started replay',
          })
        : null,
    [appliedRunDetail, hasAppliedResult, proposal.failed_step_id, proposal.status],
  );

  const flowLabel = proposal.flow_name || proposal.flow_id || 'Flow';
  const shortFailedRunId = formatShortRunId(proposal.run_id);
  const showActions = proposal.status !== 'applied' && proposal.status !== 'dismissed';

  return (
    <View
      testID={`flow-fix-proposal-card-${proposal.id}`}
      style={{
        backgroundColor: colors.surfaceRaised,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: cardBorderColor,
        overflow: 'hidden',
      }}
    >
      {/* Top semantic accent bar */}
      <View style={{ height: 3, backgroundColor: cardAccentColor }} />

      <View style={{ padding: spacing.md, gap: spacing.sm + 2 }}>
        {/* Header: Flow name + failed step badge + live status badge */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: spacing.xs,
              flex: 1,
              minWidth: 0,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                flexShrink: 1,
                minWidth: 0,
              }}
            >
              <Icon name="flows" size={13} color={colors.accent} />
              <Text
                numberOfLines={1}
                style={[
                  typography.caption,
                  { color: colors.textSecondary, fontWeight: '700', flexShrink: 1 },
                ]}
              >
                {flowLabel}
              </Text>
            </View>
            {proposal.failed_step_id ? (
              <Badge
                label={`Step: ${proposal.failed_step_id}`}
                tone="warning"
                icon="alert"
                mono
              />
            ) : null}
          </View>

          <View testID={`flow-proposal-status-${proposal.id}`}>
            <Badge
              label={statusMeta.label}
              tone={statusMeta.tone}
              icon={statusMeta.icon}
            />
          </View>
        </View>

        {/* Proposal title & diagnosis */}
        <View style={{ gap: spacing.xs }}>
          <Text
            testID={`flow-proposal-title-${proposal.id}`}
            style={[typography.headline, { color: colors.text, fontWeight: '700' }]}
          >
            {proposal.title}
          </Text>
          {proposal.diagnosis ? (
            <Text style={[typography.subhead, { color: colors.textSecondary }]}>
              {proposal.diagnosis}
            </Text>
          ) : null}
        </View>

        {/* Compact patch diff list */}
        {patchSummaries.length > 0 ? (
          <View
            testID={`flow-proposal-diff-${proposal.id}`}
            style={{
              backgroundColor: colors.codeBg,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              borderWidth: 1,
              borderColor: colors.borderSubtle,
              padding: spacing.sm,
              gap: 6,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.xs,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 5 }}>
                <Icon name="diff" size={12} color={colors.textMuted} />
                <Text
                  style={[
                    typography.caption,
                    { color: colors.textMuted, fontWeight: '600' },
                  ]}
                >
                  {`Proposed Patch (${patchSummaries.length} ${
                    patchSummaries.length === 1 ? 'change' : 'changes'
                  })`}
                </Text>
              </View>
              {patchSummaries.length > DEFAULT_VISIBLE_PATCH_ROWS ? (
                <Pressable
                  accessibilityRole="button"
                  onPress={() => setShowAllPatchOps((prev) => !prev)}
                  style={({ pressed }) => ({
                    paddingHorizontal: 6,
                    paddingVertical: 2,
                    opacity: pressed ? 0.72 : 1,
                  })}
                >
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.accent, fontWeight: '600' },
                    ]}
                  >
                    {showAllPatchOps
                      ? 'Show fewer'
                      : `Show all ${patchSummaries.length}`}
                  </Text>
                </Pressable>
              ) : null}
            </View>

            <View style={{ gap: 5 }}>
              {visiblePatchSummaries.map((entry) => {
                const diffPalette = resolveDiffPalette(entry.kind);
                return (
                  <View
                    key={`${entry.index}-${entry.symbol}-${entry.label}`}
                    style={{
                      flexDirection: 'row',
                      alignItems: 'flex-start',
                      gap: spacing.xs + 2,
                      paddingHorizontal: spacing.xs + 2,
                      paddingVertical: 5,
                      borderRadius: radius.xs,
                      borderCurve: 'continuous',
                      backgroundColor: diffPalette.bg,
                      borderWidth: 1,
                      borderColor: diffPalette.border,
                    }}
                  >
                    <Text
                      style={[
                        typography.mono,
                        {
                          width: 16,
                          textAlign: 'center',
                          color: diffPalette.fg,
                          fontWeight: '700',
                          fontSize: 12,
                          lineHeight: 17,
                        },
                      ]}
                    >
                      {entry.symbol}
                    </Text>
                    <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                      <Text
                        style={[
                          typography.mono,
                          {
                            color: colors.text,
                            fontWeight: '600',
                            fontSize: 12,
                            lineHeight: 17,
                          },
                        ]}
                      >
                        {entry.label}
                      </Text>
                      {entry.detail ? (
                        <Text
                          numberOfLines={2}
                          style={[
                            typography.mono,
                            {
                              color: colors.textMuted,
                              fontSize: 11,
                              lineHeight: 15,
                            },
                          ]}
                        >
                          {entry.detail}
                        </Text>
                      ) : null}
                    </View>
                  </View>
                );
              })}
              {hiddenPatchCount > 0 ? (
                <Text
                  style={[
                    typography.caption,
                    { color: colors.textMuted, paddingLeft: spacing.xs },
                  ]}
                >
                  {`+${hiddenPatchCount} more ${hiddenPatchCount === 1 ? 'change' : 'changes'}`}
                </Text>
              ) : null}
            </View>
          </View>
        ) : hydrating ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm,
              paddingVertical: spacing.xs,
            }}
          >
            <BridgeLoader size="xs" tone="muted" />
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Loading patch details…
            </Text>
          </View>
        ) : null}

        {/* Interactive Dry-Run Result Box */}
        {dryRunVerdict ? (() => {
          const palette = resolveResultPalette(dryRunVerdict.tone);
          return (
            <View
              testID={`flow-proposal-dryrun-result-${proposal.id}`}
              style={{
                backgroundColor: palette.bg,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: palette.border,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                gap: 5,
              }}
            >
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    flex: 1,
                    minWidth: 0,
                  }}
                >
                  <Icon
                    name={dryRunVerdict.tone === 'danger' ? 'x-circle' : 'check-circle'}
                    size={14}
                    color={palette.fg}
                  />
                  <Text
                    style={[
                      typography.subhead,
                      { color: palette.fg, fontWeight: '700', flexShrink: 1 },
                    ]}
                  >
                    {dryRunVerdict.headline}
                  </Text>
                </View>

                {dryRunId ? (
                  <Pressable
                    testID={`flow-proposal-inspect-dryrun-${proposal.id}`}
                    accessibilityRole="button"
                    accessibilityLabel="Inspect dry run"
                    onPress={() => inspectRun(dryRunId)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 4,
                      borderRadius: radius.full,
                      backgroundColor: colors.surface,
                      borderWidth: 1,
                      borderColor: palette.border,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text
                      style={[
                        typography.caption,
                        { color: palette.fg, fontWeight: '700' },
                      ]}
                    >
                      Inspect Dry Run
                    </Text>
                    <Icon name="external-link" size={11} color={palette.fg} />
                  </Pressable>
                ) : null}
              </View>

              {dryRunVerdict.metaLine ? (
                <Text
                  style={[
                    typography.mono,
                    { color: colors.textSecondary, fontSize: 11, lineHeight: 16 },
                  ]}
                >
                  {dryRunVerdict.metaLine}
                </Text>
              ) : null}
              {dryRunVerdict.summaryText ? (
                <Text style={[typography.caption, { color: colors.textSecondary }]}>
                  {dryRunVerdict.summaryText}
                </Text>
              ) : null}
              {dryRunVerdict.errorMessage ? (
                <Text style={[typography.caption, { color: colors.danger }]}>
                  {dryRunVerdict.errorMessage}
                </Text>
              ) : null}
            </View>
          );
        })() : null}

        {/* Interactive Applied & Replayed Result Box */}
        {appliedVerdict ? (() => {
          const palette = resolveResultPalette(appliedVerdict.tone);
          return (
            <View
              testID={`flow-proposal-applied-result-${proposal.id}`}
              style={{
                backgroundColor: palette.bg,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: palette.border,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                gap: 6,
              }}
            >
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.xs,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 6,
                    flex: 1,
                    minWidth: 0,
                  }}
                >
                  <Icon
                    name={appliedVerdict.tone === 'danger' ? 'alert' : 'check-circle'}
                    size={14}
                    color={palette.fg}
                  />
                  <Text
                    style={[
                      typography.subhead,
                      { color: palette.fg, fontWeight: '700', flexShrink: 1 },
                    ]}
                  >
                    {appliedVerdict.headline}
                  </Text>
                </View>

                {appliedRunId ? (
                  <Pressable
                    testID={`flow-proposal-open-applied-run-${proposal.id}`}
                    accessibilityRole="button"
                    accessibilityLabel="Open replayed run in Flows"
                    onPress={() => inspectRun(appliedRunId)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      paddingHorizontal: spacing.sm + 2,
                      paddingVertical: 5,
                      borderRadius: radius.full,
                      backgroundColor: colors.accent,
                      opacity: pressed ? 0.82 : 1,
                    })}
                  >
                    <Text
                      style={[
                        typography.caption,
                        { color: colors.onAccent, fontWeight: '700' },
                      ]}
                    >
                      Open Run in Flows
                    </Text>
                    <Icon name="external-link" size={11} color={colors.onAccent} />
                  </Pressable>
                ) : null}
              </View>

              {appliedVerdict.metaLine ? (
                <Text
                  style={[
                    typography.mono,
                    { color: colors.textSecondary, fontSize: 11, lineHeight: 16 },
                  ]}
                >
                  {appliedVerdict.metaLine}
                </Text>
              ) : null}
              {appliedVerdict.summaryText ? (
                <Text style={[typography.caption, { color: colors.textSecondary }]}>
                  {appliedVerdict.summaryText}
                </Text>
              ) : null}
              {appliedVerdict.errorMessage ? (
                <Text style={[typography.caption, { color: colors.danger }]}>
                  {appliedVerdict.errorMessage}
                </Text>
              ) : null}
            </View>
          );
        })() : null}

        {/* Inline Action Error */}
        {actionError ? (
          <View
            testID={`flow-proposal-error-${proposal.id}`}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs + 2,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: spacing.sm,
              borderRadius: radius.sm,
              borderCurve: 'continuous',
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
            }}
          >
            <Icon name="alert" size={13} color={colors.danger} />
            <Text style={[typography.caption, { color: colors.danger, flex: 1 }]}>
              {actionError}
            </Text>
          </View>
        ) : null}

        {/* Primary Action Buttons: Dry Run Fix + Apply & Replay */}
        {showActions ? (
          <View
            style={{
              flexDirection: 'row',
              flexWrap: 'wrap',
              gap: spacing.sm,
              paddingTop: 2,
            }}
          >
            <Pressable
              testID={`flow-proposal-dryrun-btn-${proposal.id}`}
              accessibilityRole="button"
              accessibilityLabel="Dry Run Fix"
              disabled={busyAction !== null}
              onPress={() => void handleDryRun()}
              style={({ pressed }) => ({
                flexGrow: 1,
                flexBasis: 148,
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                justifyContent: 'center',
                gap: 2,
                opacity: busyAction !== null ? 0.6 : pressed ? 0.8 : 1,
              })}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                {busyAction === 'dry_run' ? (
                  <BridgeLoader size="xs" tone="accent" />
                ) : (
                  <Icon name="play" size={13} color={colors.accent} />
                )}
                <Text
                  style={[
                    typography.subhead,
                    { color: colors.accent, fontWeight: '700' },
                  ]}
                >
                  {busyAction === 'dry_run' ? 'Running Dry Run…' : 'Dry Run Fix'}
                </Text>
              </View>
              <Text
                numberOfLines={1}
                style={[
                  typography.caption,
                  { color: colors.textMuted, fontSize: 11, lineHeight: 14 },
                ]}
              >
                {shortFailedRunId
                  ? `With failed event · ${shortFailedRunId}`
                  : 'With failed trigger event'}
              </Text>
            </Pressable>

            <Pressable
              testID={`flow-proposal-apply-btn-${proposal.id}`}
              accessibilityRole="button"
              accessibilityLabel="Apply and Replay"
              disabled={busyAction !== null}
              onPress={() => void handleApply()}
              style={({ pressed }) => ({
                flexGrow: 1,
                flexBasis: 148,
                minHeight: MIN_TOUCH_TARGET,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                backgroundColor: colors.accent,
                justifyContent: 'center',
                gap: 2,
                opacity: busyAction !== null ? 0.6 : pressed ? 0.84 : 1,
              })}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                {busyAction === 'apply' ? (
                  <BridgeLoader size="xs" tone="onAccent" />
                ) : (
                  <Icon name="refresh" size={13} color={colors.onAccent} />
                )}
                <Text
                  style={[
                    typography.subhead,
                    { color: colors.onAccent, fontWeight: '700' },
                  ]}
                >
                  {busyAction === 'apply' ? 'Applying & Replaying…' : 'Apply & Replay'}
                </Text>
              </View>
              <Text
                numberOfLines={1}
                style={[
                  typography.caption,
                  { color: colors.onAccent, opacity: 0.82, fontSize: 11, lineHeight: 14 },
                ]}
              >
                {proposal.failed_step_id
                  ? `Patch & replay from ${proposal.failed_step_id}`
                  : 'Patch flow & replay run'}
              </Text>
            </Pressable>
          </View>
        ) : null}

        {/* Subtle source failed run footer link */}
        {proposal.run_id ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs,
              paddingTop: 2,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
              {`Failed run: ${shortFailedRunId}`}
            </Text>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Inspect failed run"
              onPress={() => inspectRun(proposal.run_id)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 3,
                paddingVertical: 2,
                opacity: pressed ? 0.72 : 1,
              })}
            >
              <Text
                style={[
                  typography.caption,
                  { color: colors.textMuted, fontWeight: '600', fontSize: 11 },
                ]}
              >
                Inspect failed run
              </Text>
              <Icon name="chevron-right" size={11} color={colors.textMuted} />
            </Pressable>
          </View>
        ) : null}
      </View>
    </View>
  );
});
