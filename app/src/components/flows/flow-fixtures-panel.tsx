import * as Haptics from 'expo-haptics';
import React, { useMemo, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { RelativeTime } from '@/components/relative-time';
import {
  computeFixtureSuiteSummary,
  formatDurationCompact,
  formatPayloadPreview,
  formatRunShortId,
  formatRunStateLabel,
  indexFixtureResultsById,
  summarizeTriggerPayload,
} from '@/lib/flow-diff-helpers';
import { FLOW_STATE_META } from '@/lib/flows-helpers';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  FlowFixtureCaseResult,
  FlowFixtureSuiteResult,
  FlowTestFixture,
} from '@/types/flows';

export interface FlowFixturesPanelProps {
  visible: boolean;
  flowName: string;
  fixtures: FlowTestFixture[];
  suiteResult?: FlowFixtureSuiteResult | null;
  loading?: boolean;
  runningSuite?: boolean;
  deletingFixtureId?: string | null;
  onClose: () => void;
  onRunAllFixtures: () => Promise<void> | void;
  onDeleteFixture: (fixtureId: string) => Promise<void> | void;
  onInspectRun: (runId: string) => void;
}

function selectionHaptic() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

interface FixtureCardProps {
  fixture: FlowTestFixture;
  caseResult?: FlowFixtureCaseResult;
  deleting: boolean;
  expanded: boolean;
  onTogglePayload: () => void;
  onInspectRun: (runId: string) => void;
  onDelete: () => void;
}

function FixtureCard({
  fixture,
  caseResult,
  deleting,
  expanded,
  onTogglePayload,
  onInspectRun,
  onDelete,
}: FixtureCardProps) {
  const { colors } = useAppTheme();

  const expectedMeta = fixture.expected_status
    ? FLOW_STATE_META[fixture.expected_status]
    : null;
  const payloadSummary = useMemo(
    () => summarizeTriggerPayload(fixture.trigger_payload),
    [fixture.trigger_payload],
  );
  const formattedPayload = useMemo(
    () => (expanded ? formatPayloadPreview(fixture.trigger_payload) : ''),
    [expanded, fixture.trigger_payload],
  );

  const cardBorderColor = caseResult
    ? caseResult.passed
      ? colors.successBorder
      : colors.dangerBorder
    : colors.border;

  return (
    <View
      style={{
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: cardBorderColor,
        backgroundColor: colors.surface,
        padding: spacing.md,
        gap: spacing.sm + 2,
      }}
    >
      {/* Header Row: Fixture Name + Batch Result Pill */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'flex-start',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
        }}
      >
        <View style={{ flex: 1, minWidth: 160, gap: 3 }}>
          <Text style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
            {fixture.name}
          </Text>
          {fixture.description ? (
            <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
              {fixture.description}
            </Text>
          ) : null}
        </View>

        {caseResult ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: 5,
              flexShrink: 1,
              minWidth: 0,
            }}
          >
            <Badge
              label={caseResult.passed ? 'Pass' : 'Fail'}
              tone={caseResult.passed ? 'success' : 'danger'}
              icon={caseResult.passed ? 'check-circle' : 'x-circle'}
            />
            <Text
              style={[
                typography.mono,
                typography.tabular,
                { fontSize: 11.5, color: colors.textMuted },
              ]}
            >
              {formatDurationCompact(caseResult.duration_ms)}
            </Text>
          </View>
        ) : null}
      </View>

      {/* Metadata Badges Row */}
      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
        <Badge label={fixture.trigger_id} tone="accent" icon="now" mono />
        {fixture.expected_status ? (
          <Badge
            label={`Expected: ${expectedMeta?.label ?? formatRunStateLabel(fixture.expected_status)}`}
            tone={expectedMeta?.tone ?? 'neutral'}
          />
        ) : null}
        {caseResult && !caseResult.passed && caseResult.failed_step_id ? (
          <Badge
            label={`Failed at ${caseResult.failed_step_id}`}
            tone="danger"
            icon="alert"
            mono
          />
        ) : null}
      </View>

      {/* Failure Diagnostic Callout */}
      {caseResult && !caseResult.passed ? (
        <View
          style={{
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: spacing.xs + 3,
            borderRadius: radius.sm,
            borderWidth: 1,
            borderColor: colors.dangerBorder,
            backgroundColor: colors.dangerSoft,
            gap: 2,
          }}
        >
          <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
            Actual status: {formatRunStateLabel(caseResult.actual_status)}
            {caseResult.expected_status
              ? ` (expected ${formatRunStateLabel(caseResult.expected_status)})`
              : ''}
          </Text>
          {caseResult.error_message ? (
            <Text style={[typography.mono, { fontSize: 11.5, color: colors.danger }]}>
              {caseResult.error_message}
            </Text>
          ) : null}
        </View>
      ) : null}

      {/* Source Run & Timestamp Line */}
      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
        <Icon name="pin" size={12} color={colors.textMuted} />
        {fixture.source_run_id ? (
          <Text style={[typography.mono, { fontSize: 11.5, color: colors.textMuted }]}>
            Pinned from {formatRunShortId(fixture.source_run_id, 22)}
          </Text>
        ) : (
          <Text style={[typography.caption, { color: colors.textMuted }]}>Pinned fixture</Text>
        )}
        <RelativeTime
          iso={fixture.created_at}
          prefix="· "
          style={[typography.caption, { fontSize: 11.5, color: colors.textMuted }]}
        />
      </View>

      {/* Expandable Trigger Payload Preview */}
      <View
        style={{
          borderRadius: radius.sm,
          borderWidth: 1,
          borderColor: colors.borderSubtle,
          backgroundColor: colors.canvas,
          overflow: 'hidden',
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`${expanded ? 'Hide' : 'Show'} trigger payload for ${fixture.name}`}
          accessibilityState={{ expanded }}
          onPress={() => {
            selectionHaptic();
            onTogglePayload();
          }}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
            paddingHorizontal: spacing.sm + 2,
            paddingVertical: spacing.xs + 3,
            backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
          })}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1, minWidth: 0 }}>
            <Icon name="file" size={12} color={colors.textMuted} />
            <Text
              numberOfLines={1}
              style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary, flexShrink: 1 }]}
            >
              {payloadSummary}
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600', fontSize: 11 }]}>
              {expanded ? 'Hide Payload' : 'Payload'}
            </Text>
            <Icon
              name={expanded ? 'chevron-up' : 'chevron-down'}
              size={13}
              color={colors.accent}
            />
          </View>
        </Pressable>

        {expanded ? (
          <View
            style={{
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
              padding: spacing.sm + 2,
              backgroundColor: colors.codeBg,
            }}
          >
            <Text
              selectable
              style={[
                typography.mono,
                { fontSize: 11.5, lineHeight: 17, color: colors.textSecondary },
              ]}
            >
              {formattedPayload}
            </Text>
          </View>
        ) : null}
      </View>

      {/* Card Actions Row */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
          paddingTop: 2,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs + 2 }}>
          {caseResult?.run_id ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Inspect run for ${fixture.name}`}
              onPress={() => {
                selectionHaptic();
                onInspectRun(caseResult.run_id);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 34,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: pressed ? colors.surfaceRaised : colors.accentSoft,
              })}
            >
              <Icon name="external-link" size={12} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                Inspect Run
              </Text>
            </Pressable>
          ) : fixture.source_run_id ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Inspect source run ${fixture.source_run_id}`}
              onPress={() => {
                selectionHaptic();
                if (fixture.source_run_id) onInspectRun(fixture.source_run_id);
              }}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                minHeight: 34,
                paddingHorizontal: spacing.sm + 4,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.surfaceRaised : colors.canvas,
              })}
            >
              <Icon name="external-link" size={12} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Source Run
              </Text>
            </Pressable>
          ) : null}
        </View>

        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`Delete fixture ${fixture.name}`}
          disabled={deleting}
          onPress={() => {
            selectionHaptic();
            onDelete();
          }}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 5,
            minHeight: 34,
            paddingHorizontal: spacing.sm + 4,
            borderRadius: radius.sm,
            borderWidth: 1,
            borderColor: colors.dangerBorder,
            backgroundColor: pressed ? colors.dangerSoft : colors.surface,
            opacity: deleting ? 0.55 : 1,
          })}
        >
          {deleting ? (
            <BridgeLoader size="xs" tone="danger" />
          ) : (
            <Icon name="trash" size={13} color={colors.danger} />
          )}
          <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
            {deleting ? 'Deleting…' : 'Delete'}
          </Text>
        </Pressable>
      </View>
    </View>
  );
}

export function FlowFixturesPanel({
  visible,
  flowName,
  fixtures,
  suiteResult = null,
  loading = false,
  runningSuite = false,
  deletingFixtureId = null,
  onClose,
  onRunAllFixtures,
  onDeleteFixture,
  onInspectRun,
}: FlowFixturesPanelProps) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const [expandedIds, setExpandedIds] = useState<Set<string>>(() => new Set());

  const suiteSummary = useMemo(() => computeFixtureSuiteSummary(suiteResult), [suiteResult]);
  const resultsById = useMemo(() => indexFixtureResultsById(suiteResult), [suiteResult]);

  const togglePayload = (fixtureId: string) => {
    setExpandedIds((prev) => {
      const next = new Set(prev);
      if (next.has(fixtureId)) next.delete(fixtureId);
      else next.add(fixtureId);
      return next;
    });
  };

  const canRunSuite = fixtures.length > 0 && !runningSuite && !loading;

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <View
        style={{
          flex: 1,
          backgroundColor: Platform.OS === 'ios' ? colors.canvas : colors.overlay,
          justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'center',
          alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
          padding: Platform.OS === 'ios' ? 0 : spacing.md,
        }}
      >
        {Platform.OS !== 'ios' ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Close Test Fixtures modal"
            onPress={onClose}
            style={StyleSheet.absoluteFill}
          />
        ) : null}

        <View
          style={{
            flex: Platform.OS === 'ios' ? 1 : undefined,
            width: '100%',
            maxWidth: Platform.OS === 'ios' ? undefined : 680,
            maxHeight: Platform.OS === 'ios' ? undefined : '90%',
            backgroundColor: colors.canvas,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderCurve: 'continuous',
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          {/* Modal Header */}
          <ModalHeader
            title={`Test Fixtures (${fixtures.length})`}
            subtitle={flowName}
            centerClearance={86}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close Test Fixtures"
                onPress={() => {
                  selectionHaptic();
                  onClose();
                }}
                style={{
                  minHeight: MIN_TOUCH_TARGET,
                  justifyContent: 'center',
                  paddingLeft: spacing.sm,
                }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                  Done
                </Text>
              </Pressable>
            }
          />

          {/* Sticky Suite Runner Bar */}
          <View
            style={{
              backgroundColor: colors.surface,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm + 2,
              gap: spacing.sm,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.sm,
              }}
            >
              <View style={{ flex: 1, minWidth: 160 }}>
                <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                  Replay pinned real events in dry-run mode to catch regressions before publishing.
                </Text>
              </View>

              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Run All Fixtures"
                disabled={!canRunSuite}
                onPress={() => {
                  selectionHaptic();
                  void onRunAllFixtures();
                }}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: 6,
                  minHeight: 38,
                  paddingHorizontal: spacing.md + 2,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: !canRunSuite ? 0.5 : pressed ? 0.85 : 1,
                })}
              >
                {runningSuite ? (
                  <BridgeLoader size="xs" color={colors.onAccent} />
                ) : (
                  <Icon name="play" size={13} color={colors.onAccent} />
                )}
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  {runningSuite ? 'Running Suite…' : 'Run All Fixtures'}
                </Text>
              </Pressable>
            </View>

            {/* Live Running Indicator */}
            {runningSuite ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: spacing.sm,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  backgroundColor: colors.accentSoft,
                }}
              >
                <BridgeLoader size="sm" tone="accent" />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                  Running {fixtures.length} pinned fixture{fixtures.length === 1 ? '' : 's'}…
                </Text>
              </View>
            ) : suiteSummary ? (
              /* Suite Result Summary Banner */
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  flexWrap: 'wrap',
                  gap: spacing.sm,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor:
                    suiteSummary.tone === 'success'
                      ? colors.successBorder
                      : suiteSummary.tone === 'danger'
                        ? colors.dangerBorder
                        : colors.border,
                  backgroundColor:
                    suiteSummary.tone === 'success'
                      ? colors.successSoft
                      : suiteSummary.tone === 'danger'
                        ? colors.dangerSoft
                        : colors.surfaceMuted,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: 6,
                    flex: 1,
                    minWidth: 0,
                  }}
                >
                  <Icon
                    name={suiteSummary.allPassed ? 'check-circle' : 'x-circle'}
                    size={15}
                    color={
                      suiteSummary.tone === 'success'
                        ? colors.success
                        : suiteSummary.tone === 'danger'
                          ? colors.danger
                          : colors.textMuted
                    }
                  />
                  <Text
                    style={[
                      typography.caption,
                      {
                        fontWeight: '700',
                        color:
                          suiteSummary.tone === 'success'
                            ? colors.success
                            : suiteSummary.tone === 'danger'
                              ? colors.danger
                              : colors.textSecondary,
                      },
                    ]}
                  >
                    {suiteSummary.bannerLabel}
                  </Text>
                  {suiteResult?.draft_id ? <Badge label="Draft" tone="accent" /> : null}
                </View>

                <Text
                  style={[
                    typography.mono,
                    typography.tabular,
                    {
                      fontSize: 11.5,
                      color:
                        suiteSummary.tone === 'success'
                          ? colors.success
                          : suiteSummary.tone === 'danger'
                            ? colors.danger
                            : colors.textMuted,
                    },
                  ]}
                >
                  {suiteSummary.passRateLabel} · {formatDurationCompact(suiteSummary.totalDurationMs)}
                </Text>
              </View>
            ) : null}
          </View>

          {/* Fixtures List / Empty / Loading */}
          <ScrollView
            style={{ flex: Platform.OS === 'ios' ? 1 : undefined, flexShrink: 1 }}
            contentContainerStyle={{
              padding: spacing.lg,
              gap: spacing.md,
              paddingBottom: Math.max(spacing.xxl, insets.bottom + spacing.lg),
            }}
          >
            {loading && fixtures.length === 0 ? (
              <View style={{ paddingVertical: spacing.xxl, alignItems: 'center' }}>
                <BridgeLoader framed label="Loading test fixtures…" />
              </View>
            ) : fixtures.length === 0 ? (
              <View
                style={{
                  padding: spacing.xl,
                  borderRadius: radius.lg,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.surface,
                  alignItems: 'center',
                  gap: spacing.sm + 2,
                }}
              >
                <View
                  style={{
                    width: 48,
                    height: 48,
                    borderRadius: radius.full,
                    backgroundColor: colors.accentSoft,
                    borderWidth: 1,
                    borderColor: colors.accentBorder,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Icon name="pin" size={22} color={colors.accent} />
                </View>
                <Text style={[typography.headline, { color: colors.text, textAlign: 'center' }]}>
                  No Pinned Test Fixtures Yet
                </Text>
                <Text
                  style={[
                    typography.subhead,
                    { color: colors.textMuted, textAlign: 'center', maxWidth: 360 },
                  ]}
                >
                  Open any real run in the Replay Inspector and tap{' '}
                  <Text style={{ color: colors.text, fontWeight: '600' }}>
                    &ldquo;Pin as Test Fixture&rdquo;
                  </Text>{' '}
                  to freeze its trigger event as a one-tap regression test.
                </Text>
                <Badge label="Dry-run verified · 0 external writes" tone="neutral" icon="shield" />
              </View>
            ) : (
              fixtures.map((fixture) => (
                <FixtureCard
                  key={fixture.id}
                  fixture={fixture}
                  caseResult={resultsById[fixture.id]}
                  deleting={deletingFixtureId === fixture.id}
                  expanded={expandedIds.has(fixture.id)}
                  onTogglePayload={() => togglePayload(fixture.id)}
                  onInspectRun={onInspectRun}
                  onDelete={() => void onDeleteFixture(fixture.id)}
                />
              ))
            )}
          </ScrollView>
        </View>
      </View>
    </Modal>
  );
}
