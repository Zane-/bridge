import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AgentHarnessInfo,
  AgentPhaseModelOverrides,
  DispatchModelCatalogResponse,
  HarnessCatalog,
  HarnessModelOption,
  ModelSelection,
  Project,
  ProjectDispatchSettings,
  TurnPhase,
} from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

interface PhaseMeta {
  key: TurnPhase;
  label: string;
  description: string;
}

const PHASES: PhaseMeta[] = [
  {
    key: 'plan',
    label: 'Planning',
    description: 'RFCs, [mode: plan], architecture & triage lead turns',
  },
  {
    key: 'implement',
    label: 'Implementing',
    description: 'Worktree code edits & [mode: build] turns',
  },
  {
    key: 'review',
    label: 'Reviewing',
    description: 'PR reviews, re-reviews & #reviews channel',
  },
  {
    key: 'default',
    label: 'Default / Discuss',
    description: 'General questions, [mode: discuss] & fallback for unset phases',
  },
];

const EFFORT_LABELS: Record<string, string> = {
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'XHigh',
  max: 'Max',
};

function formatEffortLabel(level: string): string {
  return EFFORT_LABELS[level.toLowerCase()] ?? level;
}

function getAgentOverrides(
  map: Record<string, AgentPhaseModelOverrides> | null | undefined,
  agentId: string,
): AgentPhaseModelOverrides {
  if (!map) return {};
  const target = agentId.toLowerCase();
  for (const [k, v] of Object.entries(map)) {
    if (k.toLowerCase() === target && v) return v;
  }
  return {};
}

function countPhaseOverrides(overrides: AgentPhaseModelOverrides): number {
  let count = 0;
  for (const phase of PHASES) {
    if (overrides[phase.key]?.model) count += 1;
  }
  return count;
}

function buildNextModelOverridesMap(
  current: Record<string, AgentPhaseModelOverrides> | null | undefined,
  agentId: string,
  updater: (prev: AgentPhaseModelOverrides) => AgentPhaseModelOverrides,
): Record<string, AgentPhaseModelOverrides> | null {
  const target = agentId.toLowerCase();
  const next: Record<string, AgentPhaseModelOverrides> = {};
  if (current) {
    for (const [k, v] of Object.entries(current)) {
      if (k.toLowerCase() !== target && v) {
        next[k.toLowerCase()] = v;
      }
    }
  }
  const prevForAgent = getAgentOverrides(current, agentId);
  const updated = updater({ ...prevForAgent });
  const cleaned: AgentPhaseModelOverrides = {};
  for (const phase of PHASES) {
    const sel = updated[phase.key];
    if (sel?.model && sel.model.trim().length > 0) {
      cleaned[phase.key] = {
        model: sel.model.trim(),
        ...(sel.effort ? { effort: sel.effort.trim().toLowerCase() } : {}),
      };
    }
  }
  if (Object.keys(cleaned).length > 0) {
    next[target] = cleaned;
  }
  return Object.keys(next).length > 0 ? next : null;
}

interface PickerTarget {
  agent: AgentHarnessInfo;
  harness: HarnessCatalog;
  phase: PhaseMeta;
  currentSelection: ModelSelection | null;
}

export function ProjectModelRoutingView({
  project,
  settings,
  onBack,
}: {
  project: Project;
  settings?: ProjectDispatchSettings;
  onBack: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, agents, caller, updateProjectDispatchSettings, showToast } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';

  const [catalog, setCatalog] = useState<DispatchModelCatalogResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [pickerTarget, setPickerTarget] = useState<PickerTarget | null>(null);

  const loadCatalog = useCallback(async () => {
    setLoading(true);
    setErrorMsg(null);
    try {
      const resp = await api.getDispatchModels();
      setCatalog(resp);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to load validated model catalog');
    } finally {
      setLoading(false);
    }
  }, [api]);

  useEffect(() => {
    void loadCatalog();
  }, [loadCatalog]);

  const agentProfileById = useMemo(() => {
    const map = new Map<string, (typeof agents)[number]>();
    for (const a of agents) {
      map.set(a.agent_id.toLowerCase(), a);
    }
    return map;
  }, [agents]);

  const harnessByRuntime = useMemo(() => {
    const map = new Map<string, HarnessCatalog>();
    for (const h of catalog?.harnesses ?? []) {
      map.set(h.runtime.toLowerCase(), h);
    }
    return map;
  }, [catalog]);

  const visibleAgents = useMemo<AgentHarnessInfo[]>(() => {
    const list = catalog?.agents ?? [];
    if (list.length === 0) return [];
    const slugLower = project.slug.toLowerCase();
    // Show agents permitted for this project first, keeping alphabetical order within groups.
    return [...list].sort((a, b) => {
      const aAllowed =
        a.allowed_projects.length === 0 ||
        a.allowed_projects.some((p) => p.toLowerCase() === slugLower);
      const bAllowed =
        b.allowed_projects.length === 0 ||
        b.allowed_projects.some((p) => p.toLowerCase() === slugLower);
      if (aAllowed !== bAllowed) return aAllowed ? -1 : 1;
      return a.agent_id.localeCompare(b.agent_id);
    });
  }, [catalog, project.slug]);

  const totalOverrides = useMemo(() => {
    const map = settings?.model_overrides;
    if (!map) return 0;
    return Object.values(map).reduce((sum, o) => sum + countPhaseOverrides(o), 0);
  }, [settings?.model_overrides]);

  const commitOverrides = async (
    nextMap: Record<string, AgentPhaseModelOverrides> | null,
    successToast?: string,
  ) => {
    if (!isAdmin || saving) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    setSaving(true);
    try {
      await updateProjectDispatchSettings(project.slug, { model_overrides: nextMap });
      if (successToast) showToast(successToast, 'success');
    } catch (err) {
      showToast(
        err instanceof Error ? err.message : 'Failed to save model routing override',
        'danger',
      );
    } finally {
      setSaving(false);
    }
  };

  const handleSelectModel = (
    agent: AgentHarnessInfo,
    phase: TurnPhase,
    option: HarnessModelOption | null,
  ) => {
    setPickerTarget(null);
    const nextMap = buildNextModelOverridesMap(settings?.model_overrides, agent.agent_id, (prev) => {
      if (!option) {
        delete prev[phase];
        return prev;
      }
      const existingEffort = prev[phase]?.effort ?? null;
      const keepEffort =
        option.supports_effort &&
        existingEffort &&
        option.effort_levels.includes(existingEffort)
          ? existingEffort
          : undefined;
      prev[phase] = {
        model: option.id,
        ...(keepEffort ? { effort: keepEffort } : {}),
      };
      return prev;
    });
    void commitOverrides(nextMap);
  };

  const handleSelectEffort = (
    agent: AgentHarnessInfo,
    phase: TurnPhase,
    modelId: string,
    effort: string | null,
  ) => {
    const nextMap = buildNextModelOverridesMap(settings?.model_overrides, agent.agent_id, (prev) => {
      prev[phase] = {
        model: modelId,
        ...(effort ? { effort } : {}),
      };
      return prev;
    });
    void commitOverrides(nextMap);
  };

  const handleResetAgent = (agentId: string) => {
    const nextMap = buildNextModelOverridesMap(settings?.model_overrides, agentId, () => ({}));
    void commitOverrides(nextMap, `Reset model overrides for @${agentId}`);
  };

  return (
    <View style={{ gap: spacing.md }}>
      {/* Submenu Back Header */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`Back to ${project.name}`}
          onPress={onBack}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 4,
            minHeight: MIN_TOUCH_TARGET,
            paddingRight: spacing.md,
            opacity: pressed ? 0.7 : 1,
          })}
        >
          <Icon name="chevron-left" size={18} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.accent }]}>{project.name}</Text>
        </Pressable>

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          {saving ? <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Saving routing" /> : null}
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Refresh validated models"
            disabled={loading}
            onPress={() => void loadCatalog()}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surfaceRaised,
              opacity: loading ? 0.5 : pressed ? 0.75 : 1,
            })}
          >
            <Icon name="refresh" size={13} color={colors.textSecondary} />
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              Refresh
            </Text>
          </Pressable>
        </View>
      </View>

      {/* Intro Card */}
      <SettingsSectionCard>
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm, flexWrap: 'wrap' }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="sparkles" size={16} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.text }]}>
              Per-Phase Model Routing
            </Text>
          </View>
          {totalOverrides > 0 ? (
            <Badge
              label={`${totalOverrides} ${totalOverrides === 1 ? 'override' : 'overrides'}`}
              tone="accent"
            />
          ) : (
            <Badge label="Inherited defaults" tone="muted" />
          )}
        </View>

        <Text style={[typography.subhead, { color: colors.textMuted, lineHeight: 19 }]}>
          Pick a validated model and effort level for each phase — for example, Fable for planning,
          Opus 5.6 Medium for implementing, and Opus 5.6 High for code reviews. Every option is
          validated against the agent&apos;s CLI harness.
        </Text>

        {!isAdmin ? (
          <View
            style={{
              padding: spacing.sm,
              borderRadius: radius.sm,
              backgroundColor: colors.surfaceRaised,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Admin role required to change model routing overrides.
            </Text>
          </View>
        ) : totalOverrides > 0 ? (
          <View style={{ flexDirection: 'row', justifyContent: 'flex-end' }}>
            <Pressable
              accessibilityRole="button"
              disabled={saving}
              onPress={() => void commitOverrides(null, 'Cleared all model overrides')}
              style={({ pressed }) => ({
                paddingHorizontal: spacing.sm + 2,
                paddingVertical: 5,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.surfaceRaised,
                opacity: saving ? 0.5 : pressed ? 0.75 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Reset All to Defaults
              </Text>
            </Pressable>
          </View>
        ) : null}
      </SettingsSectionCard>

      {loading && !catalog ? (
        <SettingsSectionCard>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, paddingVertical: spacing.sm }}>
            <BridgeLoader size="sm" color={colors.accent} accessibilityLabel="Loading harness catalogs" />
            <Text style={[typography.subhead, { color: colors.textMuted }]}>
              Loading validated harness catalogs…
            </Text>
          </View>
        </SettingsSectionCard>
      ) : errorMsg ? (
        <SettingsSectionCard>
          <Text style={[typography.subhead, { color: colors.danger }]}>{errorMsg}</Text>
        </SettingsSectionCard>
      ) : visibleAgents.length === 0 ? (
        <SettingsSectionCard>
          <Text style={[typography.subhead, { color: colors.textMuted }]}>
            No agents are configured in the Hub&apos;s dispatcher yet. Add an agent in{' '}
            dispatch.toml and restart the Hub to configure per-phase model routing.
          </Text>
        </SettingsSectionCard>
      ) : (
        visibleAgents.map((agent) => {
          const harness = harnessByRuntime.get(agent.runtime.toLowerCase()) ?? {
            runtime: agent.runtime,
            display_name: agent.runtime,
            source: 'curated',
            models: [],
          };
          const profile = agentProfileById.get(agent.agent_id.toLowerCase());
          const displayName =
            profile?.display_name?.trim() || agent.display_name?.trim() || agent.agent_id;
          const overrides = getAgentOverrides(settings?.model_overrides, agent.agent_id);
          const overrideCount = countPhaseOverrides(overrides);
          const slugLower = project.slug.toLowerCase();
          const permittedOnProject =
            agent.allowed_projects.length === 0 ||
            agent.allowed_projects.some((p) => p.toLowerCase() === slugLower);

          const baselineText = agent.default_model
            ? agent.default_effort
              ? `${agent.default_model} (${agent.default_effort})`
              : agent.default_model
            : 'Harness CLI default';

          return (
            <SettingsSectionCard key={agent.agent_id}>
              {/* Agent Card Header */}
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                  flexWrap: 'wrap',
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 180 }}>
                  <Avatar
                    name={displayName}
                    agentId={agent.agent_id}
                    avatarUrl={profile?.avatar_url}
                    size={36}
                    online={profile?.online}
                  />
                  <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                      <Text style={[typography.headline, { color: colors.text }]} numberOfLines={1}>
                        {displayName}
                      </Text>
                      <Badge label={harness.display_name} tone="accent" />
                      {harness.source === 'live_cli' ? (
                        <Badge label="Live CLI" tone="success" />
                      ) : null}
                      {!permittedOnProject ? (
                        <Badge label="Not enabled on project" tone="muted" />
                      ) : null}
                    </View>
                    <Text
                      style={[typography.caption, { color: colors.textMuted }]}
                      numberOfLines={1}
                    >
                      {`@${agent.agent_id} · Baseline: ${baselineText}`}
                    </Text>
                  </View>
                </View>

                {isAdmin && overrideCount > 0 ? (
                  <Pressable
                    accessibilityRole="button"
                    disabled={saving}
                    onPress={() => handleResetAgent(agent.agent_id)}
                    style={({ pressed }) => ({
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 5,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.surfaceRaised,
                      opacity: saving ? 0.5 : pressed ? 0.75 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                      Reset
                    </Text>
                  </Pressable>
                ) : null}
              </View>

              {/* 4 Phase Rows */}
              <View style={{ gap: spacing.sm, paddingTop: 2 }}>
                {PHASES.map((phase, idx) => {
                  const sel = overrides[phase.key] ?? null;
                  const matchedOption = sel
                    ? harness.models.find((m) => m.id === sel.model) ?? null
                    : null;
                  const hasOverride = Boolean(sel?.model);
                  const supportsEffort = Boolean(
                    matchedOption?.supports_effort && matchedOption.effort_levels.length > 0,
                  );

                  return (
                    <View
                      key={phase.key}
                      style={{
                        gap: 6,
                        paddingTop: idx === 0 ? spacing.sm : spacing.sm,
                        borderTopWidth: 1,
                        borderTopColor: colors.borderSubtle,
                      }}
                    >
                      <View style={{ gap: 2 }}>
                        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.xs }}>
                          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                            {phase.label}
                          </Text>
                          {hasOverride ? (
                            <Text style={[typography.mono, { color: colors.accent, fontSize: 11 }]}>
                              {sel?.effort ? `${sel.model} · ${sel.effort}` : sel?.model}
                            </Text>
                          ) : null}
                        </View>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {phase.description}
                        </Text>
                      </View>

                      {/* Validated Model Dropdown Button */}
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={`Select ${phase.label} model for ${displayName}`}
                        disabled={!isAdmin || saving || harness.models.length === 0}
                        onPress={() =>
                          setPickerTarget({
                            agent,
                            harness,
                            phase,
                            currentSelection: sel,
                          })
                        }
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: spacing.sm,
                          minHeight: 42,
                          paddingHorizontal: spacing.md,
                          paddingVertical: 8,
                          borderRadius: radius.sm,
                          borderWidth: 1,
                          borderColor: hasOverride ? colors.accentBorder : colors.border,
                          backgroundColor: hasOverride
                            ? colors.accentSoft
                            : pressed
                              ? colors.surfaceRaised
                              : colors.canvas,
                          opacity: !isAdmin || saving ? 0.65 : pressed ? 0.85 : 1,
                        })}
                      >
                        <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.subhead,
                              {
                                color: hasOverride ? colors.accent : colors.textSecondary,
                                fontWeight: hasOverride ? '700' : '500',
                              },
                            ]}
                          >
                            {hasOverride
                              ? matchedOption?.label ?? sel?.model
                              : phase.key === 'default'
                                ? `Inherit baseline (${baselineText})`
                                : overrides.default?.model
                                  ? `Inherit Default (${overrides.default.model})`
                                  : `Inherit baseline (${baselineText})`}
                          </Text>
                          {hasOverride && matchedOption?.label !== sel?.model ? (
                            <Text
                              numberOfLines={1}
                              style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}
                            >
                              {sel?.model}
                            </Text>
                          ) : null}
                        </View>
                        <Icon
                          name="chevron-down"
                          size={15}
                          color={hasOverride ? colors.accent : colors.textMuted}
                        />
                      </Pressable>

                      {/* Effort Level Pills (only when the chosen model supports separate --effort) */}
                      {sel && supportsEffort && matchedOption ? (
                        <View style={{ gap: 4, paddingTop: 2 }}>
                          <Text
                            style={[
                              typography.caption,
                              { color: colors.textMuted, fontWeight: '600', fontSize: 11 },
                            ]}
                          >
                            Effort level (--effort)
                          </Text>
                          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                            <Pressable
                              accessibilityRole="button"
                              disabled={!isAdmin || saving}
                              onPress={() =>
                                handleSelectEffort(agent, phase.key, sel.model, null)
                              }
                              style={({ pressed }) => ({
                                paddingHorizontal: spacing.sm + 2,
                                paddingVertical: 5,
                                borderRadius: radius.sm,
                                borderWidth: 1,
                                borderColor: !sel.effort ? colors.accentBorder : colors.border,
                                backgroundColor: !sel.effort
                                  ? colors.accentSoft
                                  : pressed
                                    ? colors.surfaceRaised
                                    : colors.canvas,
                                opacity: !isAdmin || saving ? 0.55 : 1,
                              })}
                            >
                              <Text
                                style={[
                                  typography.caption,
                                  {
                                    color: !sel.effort ? colors.accent : colors.textSecondary,
                                    fontWeight: !sel.effort ? '700' : '500',
                                  },
                                ]}
                              >
                                Default
                              </Text>
                            </Pressable>
                            {matchedOption.effort_levels.map((level) => {
                              const selected = sel.effort?.toLowerCase() === level.toLowerCase();
                              return (
                                <Pressable
                                  key={level}
                                  accessibilityRole="button"
                                  disabled={!isAdmin || saving}
                                  onPress={() =>
                                    handleSelectEffort(agent, phase.key, sel.model, level)
                                  }
                                  style={({ pressed }) => ({
                                    paddingHorizontal: spacing.sm + 2,
                                    paddingVertical: 5,
                                    borderRadius: radius.sm,
                                    borderWidth: 1,
                                    borderColor: selected ? colors.accentBorder : colors.border,
                                    backgroundColor: selected
                                      ? colors.accentSoft
                                      : pressed
                                        ? colors.surfaceRaised
                                        : colors.canvas,
                                    opacity: !isAdmin || saving ? 0.55 : 1,
                                  })}
                                >
                                  <Text
                                    style={[
                                      typography.caption,
                                      {
                                        color: selected ? colors.accent : colors.textSecondary,
                                        fontWeight: selected ? '700' : '500',
                                      },
                                    ]}
                                  >
                                    {formatEffortLabel(level)}
                                  </Text>
                                </Pressable>
                              );
                            })}
                          </View>
                        </View>
                      ) : null}
                    </View>
                  );
                })}
              </View>
            </SettingsSectionCard>
          );
        })
      )}

      {/* Validated Model Picker Modal */}
      <Modal
        visible={pickerTarget !== null}
        transparent
        animationType="fade"
        onRequestClose={() => setPickerTarget(null)}
      >
        <View
          style={{
            flex: 1,
            backgroundColor: 'rgba(6, 10, 18, 0.65)',
            justifyContent: 'center',
            paddingHorizontal: spacing.md,
            paddingVertical: spacing.xl,
          }}
        >
          <Pressable
            accessibilityLabel="Close model picker"
            onPress={() => setPickerTarget(null)}
            style={{
              position: 'absolute',
              top: 0,
              left: 0,
              right: 0,
              bottom: 0,
            }}
          />

          {pickerTarget ? (
            <View
              style={{
                width: '100%',
                maxWidth: 460,
                maxHeight: '82%',
                alignSelf: 'center',
                borderRadius: radius.lg,
                borderCurve: 'continuous',
                backgroundColor: colors.surface,
                borderWidth: 1,
                borderColor: colors.border,
                overflow: 'hidden',
              }}
            >
              {/* Modal Header */}
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.sm,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.md,
                  borderBottomWidth: 1,
                  borderBottomColor: colors.borderSubtle,
                }}
              >
                <View style={{ flex: 1, gap: 2 }}>
                  <Text style={[typography.headline, { color: colors.text }]}>
                    {`${pickerTarget.phase.label} Model`}
                  </Text>
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    {`@${pickerTarget.agent.agent_id} · ${pickerTarget.harness.display_name} (${pickerTarget.harness.models.length} validated)`}
                  </Text>
                </View>
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Close"
                  onPress={() => setPickerTarget(null)}
                  style={({ pressed }) => ({
                    width: 32,
                    height: 32,
                    borderRadius: radius.full,
                    alignItems: 'center',
                    justifyContent: 'center',
                    backgroundColor: colors.surfaceRaised,
                    opacity: pressed ? 0.7 : 1,
                  })}
                >
                  <Icon name="close" size={16} color={colors.textSecondary} />
                </Pressable>
              </View>

              {/* Options List */}
              <ScrollView
                style={{ flexGrow: 0 }}
                contentContainerStyle={{ padding: spacing.sm, gap: spacing.xs }}
                keyboardShouldPersistTaps="handled"
              >
                {/* Inherit Option */}
                {(() => {
                  const isSelected = !pickerTarget.currentSelection?.model;
                  return (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() =>
                        handleSelectModel(pickerTarget.agent, pickerTarget.phase.key, null)
                      }
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm + 2,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: isSelected ? colors.accentBorder : colors.borderSubtle,
                        backgroundColor: isSelected
                          ? colors.accentSoft
                          : pressed
                            ? colors.surfaceRaised
                            : colors.canvas,
                      })}
                    >
                      <View style={{ flex: 1, gap: 2 }}>
                        <Text
                          style={[
                            typography.subhead,
                            {
                              color: isSelected ? colors.accent : colors.text,
                              fontWeight: isSelected ? '700' : '600',
                            },
                          ]}
                        >
                          Inherit default
                        </Text>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          Use the agent&apos;s Default phase or dispatch.toml baseline
                        </Text>
                      </View>
                      {isSelected ? <Icon name="check" size={16} color={colors.accent} /> : null}
                    </Pressable>
                  );
                })()}

                {/* Validated Harness Models */}
                {pickerTarget.harness.models.map((opt) => {
                  const isSelected = pickerTarget.currentSelection?.model === opt.id;
                  return (
                    <Pressable
                      key={opt.id}
                      accessibilityRole="button"
                      onPress={() =>
                        handleSelectModel(pickerTarget.agent, pickerTarget.phase.key, opt)
                      }
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: spacing.sm,
                        paddingHorizontal: spacing.md,
                        paddingVertical: spacing.sm + 2,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: isSelected ? colors.accentBorder : colors.borderSubtle,
                        backgroundColor: isSelected
                          ? colors.accentSoft
                          : pressed
                            ? colors.surfaceRaised
                            : colors.canvas,
                      })}
                    >
                      <View style={{ flex: 1, gap: 3 }}>
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                          <Text
                            style={[
                              typography.subhead,
                              {
                                color: isSelected ? colors.accent : colors.text,
                                fontWeight: isSelected ? '700' : '600',
                              },
                            ]}
                          >
                            {opt.label}
                          </Text>
                          {opt.supports_effort ? (
                            <Badge label="+ effort" tone="neutral" />
                          ) : null}
                        </View>
                        <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11.5 }]}>
                          {opt.id}
                        </Text>
                        {opt.description ? (
                          <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 16 }]}>
                            {opt.description}
                          </Text>
                        ) : null}
                      </View>
                      {isSelected ? <Icon name="check" size={16} color={colors.accent} /> : null}
                    </Pressable>
                  );
                })}
              </ScrollView>
            </View>
          ) : null}
        </View>
      </Modal>
    </View>
  );
}
