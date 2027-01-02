import React, { useMemo, useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon, type IconName } from '@/components/icon';
import {
  FLOW_CATEGORY_META,
  FLOW_RUNTIME_META,
  FLOW_STATE_META,
  deriveFlowRuntime,
  filterFlowsByTab,
  flattenFlowSteps,
  formatDurationMs,
  formatFlowBudgetSummary,
} from '@/lib/flows-helpers';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  FlowBlockDefinition,
  FlowDraft,
  FlowListFilter,
  FlowRecord,
} from '@/types/flows';

const MAGIC_STARTERS: readonly { label: string; prompt: string }[] = [
  {
    label: 'Crates PR Guard',
    prompt:
      'Watch PRs touching crates/, run tests, review with opposite model, and gate high findings behind my approval',
  },
  {
    label: 'Playwright Flake Healer',
    prompt:
      'When GitHub CI fails, detect flaky Playwright traces with a custom block and auto-fix regressions in a draft PR',
  },
  {
    label: 'Slack Release Bot',
    prompt:
      'Every weekday at 9am, summarize merged PRs and post a changelog to Slack #releases',
  },
];

function categoryIconName(cat?: string): IconName {
  switch (cat) {
    case 'core':
      return 'now';
    case 'logic':
      return 'code-branch';
    case 'github':
      return 'code-branch';
    case 'dev':
      return 'terminal';
    case 'bridge':
      return 'layers';
    case 'agent':
      return 'sparkles';
    default:
      return 'flows';
  }
}

export interface FlowsListViewProps {
  flows: FlowRecord[];
  drafts: FlowDraft[];
  blocksById: ReadonlyMap<string, FlowBlockDefinition>;
  filter: FlowListFilter;
  onChangeFilter: (next: FlowListFilter) => void;
  loading?: boolean;
  refreshing?: boolean;
  busyFlowId?: string | null;
  onRefresh: () => void;
  onDraftWithAgent: (prompt: string) => void;
  onResumeDraft: (draft: FlowDraft) => void;
  onOpenBuilder: (flow: FlowRecord) => void;
  onToggleEnabled: (flow: FlowRecord, enabled: boolean) => void;
  onCloneBuiltin: (flow: FlowRecord) => void;
  onDryRun: (flow: FlowRecord) => void;
  onRunLive: (flow: FlowRecord) => void;
  onInspectRun: (runId: string) => void;
  onDebugFailedRun?: (runId: string) => void;
}

export function FlowsListView({
  flows,
  drafts,
  blocksById,
  filter,
  onChangeFilter,
  loading = false,
  refreshing = false,
  busyFlowId = null,
  onRefresh,
  onDraftWithAgent,
  onResumeDraft,
  onOpenBuilder,
  onToggleEnabled,
  onCloneBuiltin,
  onDryRun,
  onRunLive,
  onInspectRun,
  onDebugFailedRun,
}: FlowsListViewProps) {
  const { colors, mode } = useAppTheme();
  const [composePrompt, setComposePrompt] = useState('');
  const [search, setSearch] = useState('');

  const counts = useMemo(() => {
    const builtin = flows.filter((f) => f.source === 'builtin').length;
    const user = flows.length - builtin;
    return { all: flows.length, user, builtin };
  }, [flows]);

  const visibleFlows = useMemo(
    () => filterFlowsByTab(flows, filter, search),
    [flows, filter, search],
  );

  const activeDrafts = useMemo(
    () => drafts.filter((d) => d.status === 'active'),
    [drafts],
  );

  const filterPills: { key: FlowListFilter; label: string; count: number }[] = [
    { key: 'all', label: 'All', count: counts.all },
    { key: 'user', label: 'My Flows', count: counts.user },
    { key: 'builtin', label: 'Built-ins', count: counts.builtin },
  ];

  const handleComposeSubmit = () => {
    const trimmed = composePrompt.trim();
    if (!trimmed) {
      onDraftWithAgent('');
      return;
    }
    setComposePrompt('');
    onDraftWithAgent(trimmed);
  };

  return (
    <BridgeRefreshScrollView
      refreshing={refreshing}
      onRefresh={onRefresh}
      contentContainerStyle={{
        padding: spacing.lg,
        gap: spacing.md,
        paddingBottom: spacing.xxl,
      }}
    >
      {/* Magic Compose AI Bar */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.lg,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.accentBorder,
          padding: spacing.md,
          gap: spacing.sm,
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
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="sparkles" size={15} color={colors.accent} />
            <Text style={[typography.subhead, { color: colors.accent, fontWeight: '700' }]}>
              Magic Compose
            </Text>
          </View>
          <Badge label="Conversational Draft" tone="accent" />
        </View>

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <View style={{ flex: 1, minWidth: 0 }}>
            <BridgeTextInput
              value={composePrompt}
              onChangeText={setComposePrompt}
              onSubmitEditing={handleComposeSubmit}
              placeholder="Describe a workflow to draft with an agent..."
              placeholderTextColor={colors.textMuted}
              returnKeyType="send"
              style={[
                typography.subhead,
                {
                  minHeight: 38,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                },
              ]}
            />
          </View>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Draft workflow with agent"
            onPress={handleComposeSubmit}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              minHeight: 38,
              paddingHorizontal: spacing.md,
              borderRadius: radius.sm,
              backgroundColor: colors.accent,
              opacity: pressed ? 0.82 : 1,
            })}
          >
            <Icon name="sparkles" size={13} color={colors.onAccent} />
            <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
              Draft
            </Text>
          </Pressable>
        </View>

        <ScrollView
          horizontal
          showsHorizontalScrollIndicator={false}
          contentContainerStyle={{ gap: 6 }}
        >
          {MAGIC_STARTERS.map((starter) => (
            <Pressable
              key={starter.label}
              accessibilityRole="button"
              onPress={() => onDraftWithAgent(starter.prompt)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 5,
                borderRadius: radius.full,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: pressed ? colors.accentSoft : colors.surfaceRaised,
              })}
            >
              <Icon name="plus" size={11} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                {starter.label}
              </Text>
            </Pressable>
          ))}
        </ScrollView>
      </View>

      {/* Active Drafts Banner */}
      {activeDrafts.length > 0 ? (
        <View style={{ gap: spacing.xs }}>
          <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
            Active Drafts ({activeDrafts.length})
          </Text>
          {activeDrafts.map((draft) => (
            <Pressable
              key={draft.id}
              accessibilityRole="button"
              onPress={() => onResumeDraft(draft)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.sm,
                padding: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                opacity: pressed ? 0.85 : 1,
              })}
            >
              <View style={{ flex: 1, minWidth: 160, gap: 2 }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <Icon name="sparkles" size={14} color={colors.accent} />
                  <Text
                    numberOfLines={1}
                    style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}
                  >
                    {draft.spec.name || 'Untitled Draft'}
                  </Text>
                  <Badge label={`Draft · rev ${draft.revision}`} tone="accent" />
                </View>
                <Text style={[typography.caption, { color: colors.textSecondary }]}>
                  {draft.spec.steps.length} step{draft.spec.steps.length === 1 ? '' : 's'}
                  {draft.draft_blocks.length > 0
                    ? ` · ${draft.draft_blocks.length} custom block${draft.draft_blocks.length === 1 ? '' : 's'}`
                    : ''}
                </Text>
              </View>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Resume
                </Text>
                <Icon name="chevron-right" size={14} color={colors.accent} />
              </View>
            </Pressable>
          ))}
        </View>
      ) : null}

      {/* Top Filter Pill Bar: All | My Flows | Built-ins + Search */}
      <View style={{ gap: spacing.sm }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
          {filterPills.map((pill) => {
            const active = filter === pill.key;
            return (
              <Pressable
                key={pill.key}
                accessibilityRole="button"
                accessibilityState={{ selected: active }}
                onPress={() => onChangeFilter(pill.key)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 32,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.full,
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : colors.border,
                  backgroundColor: active
                    ? colors.accentSoft
                    : pressed
                      ? colors.surfaceRaised
                      : colors.surface,
                })}
              >
                <Text
                  style={[
                    typography.caption,
                    {
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '700' : '600',
                    },
                  ]}
                >
                  {pill.label}
                </Text>
                <Text
                  style={[
                    typography.caption,
                    typography.tabular,
                    {
                      color: active ? colors.accent : colors.textMuted,
                      fontSize: 11,
                    },
                  ]}
                >
                  {pill.count}
                </Text>
              </Pressable>
            );
          })}
        </View>

        <BridgeTextInput
          value={search}
          onChangeText={setSearch}
          placeholder="Search flows, built-ins, triggers, or toolchains..."
          placeholderTextColor={colors.textMuted}
          style={[
            typography.subhead,
            {
              minHeight: 36,
              paddingHorizontal: spacing.sm + 2,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surface,
              color: colors.text,
            },
          ]}
        />
      </View>

      {/* Flow Cards */}
      {loading && flows.length === 0 ? (
        <View style={{ paddingVertical: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
          <BridgeLoader size="md" color={colors.accent} accessibilityLabel="Loading flows" />
          <Text style={[typography.caption, { color: colors.textMuted }]}>Loading Flows…</Text>
        </View>
      ) : visibleFlows.length === 0 ? (
        <View
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderWidth: 1,
            borderColor: colors.border,
            padding: spacing.xl,
            alignItems: 'center',
            gap: spacing.sm,
          }}
        >
          <Icon name="flows" size={24} color={colors.textMuted} />
          <Text style={[typography.headline, { color: colors.text }]}>
            {filter === 'user' ? 'No custom flows yet' : 'No matching flows'}
          </Text>
          <Text
            style={[
              typography.caption,
              { color: colors.textMuted, textAlign: 'center', maxWidth: 280 },
            ]}
          >
            {filter === 'user'
              ? 'Draft one with Magic Compose above, or clone any Built-in Flow to customize it.'
              : 'Try switching filter pills or clearing your search query.'}
          </Text>
        </View>
      ) : (
        <View style={{ gap: spacing.md }}>
          {visibleFlows.map((flow) => {
            const isBuiltin = flow.source === 'builtin';
            const isLegacy = flow.source === 'legacy_autopilot';
            const busy = busyFlowId === flow.id;
            const runtime = deriveFlowRuntime(flow.spec, blocksById);
            const rtMeta = FLOW_RUNTIME_META[runtime];
            const flatSteps = flattenFlowSteps(flow.spec.steps);
            const trigBlock = blocksById.get(flow.spec.trigger.use);
            const trigCat = trigBlock?.category ?? 'core';
            const lastRun = flow.last_run;
            const lastMeta = lastRun ? FLOW_STATE_META[lastRun.status] : null;

            const previewNodes = [
              {
                key: '__trigger__',
                cat: trigCat,
                icon: categoryIconName(trigCat),
              },
              ...flatSteps.slice(0, 5).map((entry) => {
                const blk = blocksById.get(entry.step.use);
                const cat = blk?.category ?? 'logic';
                return {
                  key: entry.step.id,
                  cat,
                  icon: categoryIconName(cat),
                };
              }),
            ];

            return (
              <View
                key={flow.id}
                style={{
                  backgroundColor: colors.surface,
                  borderRadius: radius.lg,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor:
                    lastRun?.status === 'failed'
                      ? colors.dangerBorder
                      : lastRun?.status === 'waiting_approval'
                        ? colors.warningBorder
                        : colors.border,
                  padding: spacing.md,
                  gap: spacing.sm,
                }}
              >
                {/* Header row */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    justifyContent: 'space-between',
                    gap: spacing.sm,
                  }}
                >
                  <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: 6,
                      }}
                    >
                      <Text
                        numberOfLines={2}
                        style={[typography.headline, { color: colors.text, flexShrink: 1 }]}
                      >
                        {flow.name}
                      </Text>
                      <Badge
                        label={rtMeta.label}
                        tone={rtMeta.tone}
                        icon={runtime === 'deterministic' ? 'now' : 'sparkles'}
                      />
                      {isBuiltin ? <Badge label="Built-in" tone="neutral" /> : null}
                      {isLegacy ? <Badge label="Autopilot" tone="muted" /> : null}
                      {flow.toolchain ? <Badge label={flow.toolchain} tone="muted" /> : null}
                    </View>
                    {flow.description ? (
                      <Text
                        numberOfLines={2}
                        style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}
                      >
                        {flow.description}
                      </Text>
                    ) : null}
                  </View>

                  <BridgeSwitch
                    value={flow.enabled}
                    disabled={busy}
                    onValueChange={(next) => onToggleEnabled(flow, next)}
                    accessibilityLabel={`Toggle ${flow.name}`}
                  />
                </View>

                {/* Trigger pill + step count + budget/cooldown meter */}
                {(() => {
                  const budget = formatFlowBudgetSummary(flow.spec.limits, flow.usage);
                  const budgetTone =
                    budget.tone === 'danger'
                      ? 'danger'
                      : budget.tone === 'warning'
                        ? 'warning'
                        : budget.tone === 'success'
                          ? 'success'
                          : 'muted';
                  return (
                    <View style={{ gap: 6 }}>
                      <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                        <Badge
                          label={trigBlock?.name ?? flow.trigger_kind ?? flow.spec.trigger.use}
                          tone="accent"
                          icon="now"
                        />
                        <Badge
                          label={`${flatSteps.length} step${flatSteps.length === 1 ? '' : 's'}`}
                          tone="muted"
                        />
                        {budget.hasLimits ? (
                          <Badge
                            label={budget.compactLabel}
                            tone={budgetTone}
                            icon={
                              budget.status === 'exceeded'
                                ? 'alert'
                                : budget.isCoolingDown
                                  ? 'clock'
                                  : 'shield'
                            }
                          />
                        ) : null}
                        {!budget.isCoolingDown &&
                        budget.hasLimits &&
                        budget.cooldownLabel &&
                        (budget.runsLabel || budget.costLabel) ? (
                          <Badge label={budget.cooldownLabel} tone="muted" icon="clock" />
                        ) : null}
                      </View>
                      {budget.hasLimits && (budget.runsRatio > 0 || budget.costRatio > 0) ? (
                        <View
                          style={{
                            height: 4,
                            borderRadius: radius.full,
                            backgroundColor: colors.borderSubtle,
                            overflow: 'hidden',
                          }}
                        >
                          <View
                            style={{
                              height: 4,
                              width: `${Math.min(100, Math.max(4, Math.round(Math.max(budget.runsRatio, budget.costRatio) * 100)))}%`,
                              borderRadius: radius.full,
                              backgroundColor:
                                budget.status === 'exceeded'
                                  ? colors.danger
                                  : budget.status === 'warning'
                                    ? colors.warning
                                    : colors.success,
                            }}
                          />
                        </View>
                      ) : null}
                    </View>
                  );
                })()}

                {/* Mini Shortcuts Pipeline Preview */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: 5,
                    paddingHorizontal: spacing.sm,
                    paddingVertical: 6,
                    borderRadius: radius.sm,
                    backgroundColor: colors.surfaceMuted,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                  }}
                >
                  {previewNodes.map((node, idx) => {
                    const catColor =
                      mode === 'light'
                        ? FLOW_CATEGORY_META[node.cat].light
                        : FLOW_CATEGORY_META[node.cat].dark;
                    return (
                      <React.Fragment key={`${node.key}_${idx}`}>
                        {idx > 0 ? (
                          <Text style={[typography.caption, { color: colors.textMuted }]}>›</Text>
                        ) : null}
                        <View
                          style={{
                            width: 24,
                            height: 24,
                            borderRadius: 7,
                            alignItems: 'center',
                            justifyContent: 'center',
                            backgroundColor: colors.surfaceRaised,
                            borderWidth: 1,
                            borderColor: colors.border,
                          }}
                        >
                          <Icon name={node.icon} size={12} color={catColor} />
                        </View>
                      </React.Fragment>
                    );
                  })}
                  {flatSteps.length > 5 ? (
                    <Badge label={`+${flatSteps.length - 5}`} tone="muted" />
                  ) : null}
                </View>

                {/* Last Run Summary */}
                {lastRun && lastMeta ? (
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Badge
                      label={lastRun.is_dry_run ? `${lastMeta.label} (Dry Run)` : lastMeta.label}
                      tone={lastMeta.tone}
                    />
                    <Text
                      style={[
                        typography.caption,
                        typography.tabular,
                        { color: colors.textMuted },
                      ]}
                    >
                      {`${formatDurationMs(lastRun.duration_ms)} · $${lastRun.cost_usd.toFixed(2)}`}
                    </Text>
                  </View>
                ) : null}

                {/* Action Buttons */}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: 6,
                    paddingTop: spacing.xs,
                    borderTopWidth: 1,
                    borderTopColor: colors.borderSubtle,
                  }}
                >
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => onOpenBuilder(flow)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 30,
                      paddingHorizontal: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="edit" size={12} color={colors.accent} />
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      {isBuiltin ? 'Inspect' : 'Edit'}
                    </Text>
                  </Pressable>

                  {isBuiltin ? (
                    <Pressable
                      accessibilityRole="button"
                      disabled={busy}
                      onPress={() => onCloneBuiltin(flow)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        minHeight: 30,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        backgroundColor: colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: colors.border,
                        opacity: busy ? 0.5 : pressed ? 0.8 : 1,
                      })}
                    >
                      <Icon name="copy" size={12} color={colors.textSecondary} />
                      <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                        Clone
                      </Text>
                    </Pressable>
                  ) : null}

                  <Pressable
                    accessibilityRole="button"
                    disabled={busy}
                    onPress={() => onDryRun(flow)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 30,
                      paddingHorizontal: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                      opacity: busy ? 0.5 : pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="shield" size={12} color={colors.textSecondary} />
                    <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                      Dry Run
                    </Text>
                  </Pressable>

                  <Pressable
                    accessibilityRole="button"
                    disabled={busy}
                    onPress={() => onRunLive(flow)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 30,
                      paddingHorizontal: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                      opacity: busy ? 0.5 : pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="play" size={12} color={colors.textSecondary} />
                    <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                      Run
                    </Text>
                  </Pressable>

                  {lastRun ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() =>
                        lastRun.status === 'failed' && onDebugFailedRun
                          ? onDebugFailedRun(lastRun.id)
                          : onInspectRun(lastRun.id)
                      }
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        minHeight: 30,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        marginLeft: 'auto',
                        backgroundColor:
                          lastRun.status === 'failed' ? colors.dangerSoft : colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor:
                          lastRun.status === 'failed' ? colors.dangerBorder : colors.border,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <Icon
                        name={lastRun.status === 'failed' ? 'bug' : 'clock'}
                        size={12}
                        color={lastRun.status === 'failed' ? colors.danger : colors.textSecondary}
                      />
                      <Text
                        style={[
                          typography.caption,
                          {
                            color:
                              lastRun.status === 'failed' ? colors.danger : colors.textSecondary,
                            fontWeight: '700',
                          },
                        ]}
                      >
                        {lastRun.status === 'failed' ? 'Debug' : 'History'}
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              </View>
            );
          })}
        </View>
      )}
    </BridgeRefreshScrollView>
  );
}
