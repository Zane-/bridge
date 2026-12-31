import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ProjectIcon } from '@/components/project-icon';
import { formatDefaultBranchChecksBadge } from '@/lib/default-branch-checks';
import {
  DEFAULT_PROJECT_DETAIL_TAB,
  PROJECT_DETAIL_TABS,
  resolveProjectDetailTabDots,
  type ProjectDetailTabDotTone,
  type ProjectDetailTabKey,
} from '@/lib/project-detail-tabs';
import {
  formatMemorySummaryLine,
  normalizeProjectMemoriesResponse,
} from '@/lib/project-memory';
import { summarizeEffectiveSkills } from '@/lib/project-skills';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AgentDispatchSettings,
  BuildPriority,
  Project,
  ProjectDispatchSettings,
  ProjectDispatchSettingsPatch,
  ProjectMemoriesCounts,
  UpsertProjectInput,
} from '@/types/bridge';

import { ProjectBuildTab } from './project-build-tab';
import { ProjectGeneralTab } from './project-general-tab';
import { ProjectHooksCard } from './project-hooks-card';
import { ProjectIconEditorModal } from './project-icon-editor-modal';
import { ProjectPermissionsTab } from './project-permissions-tab';
import { resolveEffectiveToolchains } from './project-toolchains-card';
import { SettingsGroup, SettingsRow, SettingsSectionCard } from './settings-primitives';
import { TaskSyncCard } from './task-sync-card';

export function ProjectDetailView({
  project,
  settings,
  activeTab: controlledTab,
  onSelectTab,
  onBack,
  onOpenAutopilots,
  onOpenModelRouting,
  onOpenSkills,
  onOpenMemory,
  onOpenMembers,
  onOpenDispatchConfig,
}: {
  project: Project;
  settings?: ProjectDispatchSettings;
  activeTab?: ProjectDetailTabKey;
  onSelectTab?: (tab: ProjectDetailTabKey) => void;
  onBack: () => void;
  onOpenAutopilots: () => void;
  onOpenModelRouting: () => void;
  onOpenSkills: () => void;
  onOpenMemory: () => void;
  onOpenMembers: () => void;
  onOpenDispatchConfig?: () => void;
}) {
  const { colors } = useAppTheme();
  const {
    api,
    activeProjectSlug,
    agentDispatchSettings,
    agents,
    autopilots,
    bridges,
    caller,
    memoryRevision,
    syncingGitHub,
    loadAutopilots,
    selectProject,
    syncGitHub,
    upsertProject,
    updateAgentDispatchSettings,
    updateProjectDispatchSettings,
    copyText,
    showToast,
  } = useBridgeStore();

  const [localTab, setLocalTab] = useState<ProjectDetailTabKey>(
    controlledTab ?? DEFAULT_PROJECT_DETAIL_TAB,
  );
  const activeTab = controlledTab ?? localTab;
  const handleSelectTab = (next: ProjectDetailTabKey) => {
    if (next === activeTab) return;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    if (onSelectTab) {
      onSelectTab(next);
    } else {
      setLocalTab(next);
    }
  };

  const [skillsSummary, setSkillsSummary] = useState<{
    active: number;
    total: number;
  } | null>(null);
  const [memoryCounts, setMemoryCounts] = useState<ProjectMemoriesCounts | null>(null);

  useEffect(() => {
    void loadAutopilots(project.slug);
  }, [loadAutopilots, project.slug]);

  useEffect(() => {
    let cancelled = false;
    setSkillsSummary(null);
    void api
      .listProjectSkills(project.slug)
      .then((res) => {
        if (!cancelled) setSkillsSummary(summarizeEffectiveSkills(res.skills));
      })
      .catch(() => {
        if (!cancelled) setSkillsSummary(null);
      });
    return () => {
      cancelled = true;
    };
  }, [api, project.slug]);

  useEffect(() => {
    let cancelled = false;
    void api
      .listProjectMemories(project.slug)
      .then((res) => {
        if (!cancelled) setMemoryCounts(normalizeProjectMemoriesResponse(res, project.slug).counts);
      })
      .catch(() => {
        if (!cancelled) setMemoryCounts(null);
      });
    return () => {
      cancelled = true;
    };
  }, [api, project.slug, memoryRevision]);

  const activeAutopilotsCount = useMemo(
    () =>
      autopilots.filter(
        (r) => r.project_slug.toLowerCase() === project.slug.toLowerCase() && r.enabled,
      ).length,
    [autopilots, project.slug],
  );
  const totalAutopilotsCount = useMemo(
    () =>
      autopilots.filter((r) => r.project_slug.toLowerCase() === project.slug.toLowerCase()).length,
    [autopilots, project.slug],
  );
  const mainChecksBadge = useMemo(
    () => formatDefaultBranchChecksBadge(bridges.github.main_checks),
    [bridges.github.main_checks],
  );
  const modelOverridesCount = useMemo(() => {
    const map = settings?.model_overrides;
    if (!map) return 0;
    let total = 0;
    for (const agentMap of Object.values(map)) {
      if (!agentMap) continue;
      if (agentMap.plan?.model) total += 1;
      if (agentMap.implement?.model) total += 1;
      if (agentMap.review?.model) total += 1;
      if (agentMap.default?.model) total += 1;
    }
    return total;
  }, [settings?.model_overrides]);

  const isActive = project.slug === activeProjectSlug;
  const isAdmin = caller?.role === 'admin';

  // Editable project metadata fields
  const [name, setName] = useState(project.name);
  const [repo, setRepo] = useState(project.repo ?? '');
  const [defaultBranch, setDefaultBranch] = useState(project.default_branch || 'main');
  const [goal, setGoal] = useState(project.goal ?? '');
  const [conventions, setConventions] = useState(project.conventions ?? '');
  const [codepathsText, setCodepathsText] = useState((project.codepaths ?? []).join('\n'));
  const [discordChannelId, setDiscordChannelId] = useState(project.discord_channel_id ?? '');

  const [savingMeta, setSavingMeta] = useState(false);
  const [savingPerms, setSavingPerms] = useState(false);
  const [optimisticBuildPriority, setOptimisticBuildPriority] = useState<BuildPriority | null>(
    null,
  );
  const [confirmAutoMergeOpen, setConfirmAutoMergeOpen] = useState(false);
  const [iconEditorOpen, setIconEditorOpen] = useState(false);

  useEffect(() => {
    setName(project.name);
    setRepo(project.repo ?? '');
    setDefaultBranch(project.default_branch || 'main');
    setGoal(project.goal ?? '');
    setConventions(project.conventions ?? '');
    setCodepathsText((project.codepaths ?? []).join('\n'));
    setDiscordChannelId(project.discord_channel_id ?? '');
    setOptimisticBuildPriority(null);
    setConfirmAutoMergeOpen(false);
  }, [
    project.slug,
    project.name,
    project.repo,
    project.default_branch,
    project.goal,
    project.conventions,
    project.codepaths,
    project.discord_channel_id,
  ]);

  useEffect(() => {
    setOptimisticBuildPriority(null);
  }, [settings?.build_priority, settings?.local?.build_priority]);

  const parsedCodepaths = useMemo(
    () =>
      codepathsText
        .split(/[\n,]+/)
        .map((s) => s.trim())
        .filter(Boolean),
    [codepathsText],
  );
  const repoDirty = (repo.trim() || '') !== (project.repo ?? '');
  const defaultBranchDirty = (defaultBranch.trim() || 'main') !== (project.default_branch || 'main');
  const codepathsDirty = parsedCodepaths.join('\n') !== (project.codepaths ?? []).join('\n');
  const metaDirty =
    name.trim() !== project.name ||
    goal.trim() !== (project.goal ?? '') ||
    conventions.trim() !== (project.conventions ?? '') ||
    (discordChannelId.trim() || '') !== (project.discord_channel_id ?? '') ||
    (isAdmin && (repoDirty || defaultBranchDirty || codepathsDirty));

  const agentIds = useMemo(
    () =>
      agents
        .map((a) => a.agent_id)
        .filter(Boolean)
        .sort((a, b) => a.localeCompare(b)),
    [agents],
  );
  const agentSettingsById = useMemo(() => {
    const map = new Map<string, AgentDispatchSettings>();
    for (const s of agentDispatchSettings) {
      map.set(s.agent_id.toLowerCase(), s);
    }
    return map;
  }, [agentDispatchSettings]);

  const agentAllowsThisProject = (agentId: string): boolean => {
    const row = agentSettingsById.get(agentId.toLowerCase());
    if (!row || row.allowed_projects == null) return true;
    return row.allowed_projects.some((p) => p.toLowerCase() === project.slug.toLowerCase());
  };

  const allowedAgentsOverride = settings?.allowed_agents ?? null;
  const projectScopedAgents = allowedAgentsOverride ?? agentIds;
  const effectiveAllowedAgents = projectScopedAgents.filter((a) => agentAllowsThisProject(a));
  const anyBlockedByAgentAllowlist = agentIds.some((id) => !agentAllowsThisProject(id));
  const leadCandidateAgents = useMemo(() => {
    const allowedSet = new Set(effectiveAllowedAgents.map((a) => a.toLowerCase()));
    return agentIds.filter((a) => allowedSet.has(a.toLowerCase()));
  }, [agentIds, effectiveAllowedAgents]);

  const patchPerms = async (patch: ProjectDispatchSettingsPatch): Promise<boolean> => {
    if (!isAdmin || savingPerms) return false;
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
    setSavingPerms(true);
    try {
      await updateProjectDispatchSettings(project.slug, patch);
      return true;
    } catch (err) {
      showToast(
        err instanceof Error ? err.message : 'Failed to update project permissions',
        'danger',
      );
      return false;
    } finally {
      setSavingPerms(false);
    }
  };

  const toggleAllowedAgent = (agentId: string) => {
    if (!isAdmin || savingPerms) return;
    const lower = agentId.toLowerCase();
    const currentlyAllowed = effectiveAllowedAgents.some((a) => a.toLowerCase() === lower);
    if (!currentlyAllowed && allowedAgentsOverride === null) {
      const row = agentSettingsById.get(lower);
      const existingProjects = row?.allowed_projects ?? [];
      const nextProjects = existingProjects.some(
        (p) => p.toLowerCase() === project.slug.toLowerCase(),
      )
        ? existingProjects
        : [...existingProjects, project.slug];
      if (Platform.OS !== 'web') {
        void Haptics.selectionAsync().catch(() => {});
      }
      setSavingPerms(true);
      void updateAgentDispatchSettings(agentId, { allowed_projects: nextProjects })
        .catch((err) => {
          showToast(
            err instanceof Error ? err.message : 'Failed to update agent permissions',
            'danger',
          );
        })
        .finally(() => {
          setSavingPerms(false);
        });
      return;
    }
    const next = currentlyAllowed
      ? effectiveAllowedAgents.filter((a) => a.toLowerCase() !== lower)
      : [...effectiveAllowedAgents, agentId];
    const patch: ProjectDispatchSettingsPatch = { allowed_agents: next };
    if (currentlyAllowed && settings?.lead_agent && settings.lead_agent.toLowerCase() === lower) {
      patch.lead_agent = null;
    }
    void patchPerms(patch);
  };

  const handleSaveMeta = async () => {
    if (!metaDirty || savingMeta || !name.trim()) return;
    setSavingMeta(true);
    try {
      const payload: UpsertProjectInput = {
        slug: project.slug,
        name: name.trim(),
        goal: goal.trim(),
        conventions: conventions.trim(),
        discord_channel_id: discordChannelId.trim() || null,
      };
      if (isAdmin) {
        if (repoDirty) payload.repo = repo.trim();
        if (defaultBranchDirty) payload.default_branch = defaultBranch.trim() || 'main';
        if (codepathsDirty) payload.codepaths = parsedCodepaths;
      }
      await upsertProject(payload);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to save project details', 'danger');
    } finally {
      setSavingMeta(false);
    }
  };

  const hasLocalBlock = settings?.local != null;
  const localKnownMissing = settings?.local === null;
  const localEnabled = settings?.local?.enabled ?? false;
  const localAutonomous = settings?.local?.allow_agent_worktree_edit ?? false;
  const localLead = settings?.local?.lead_agent ?? null;
  const localBuildPriority = settings?.local?.build_priority ?? null;
  const serverBuildPriority: BuildPriority =
    settings?.build_priority ?? localBuildPriority ?? 'normal';
  const activeBuildPriority: BuildPriority = optimisticBuildPriority ?? serverBuildPriority;

  const handleSelectBuildPriority = (next: BuildPriority | null) => {
    if (!isAdmin || savingPerms) return;
    if (next !== null && next === activeBuildPriority && settings?.build_priority === next) {
      return;
    }
    setOptimisticBuildPriority(next ?? localBuildPriority ?? 'normal');
    void patchPerms({ build_priority: next }).then(() => {
      setOptimisticBuildPriority(null);
    });
  };

  const effectiveEnabled = hasLocalBlock
    ? localEnabled && (settings?.enabled ?? true)
    : settings?.enabled ?? false;
  const effectiveAutonomous = hasLocalBlock
    ? localAutonomous && (settings?.allow_agent_worktree_edit ?? true)
    : settings?.allow_agent_worktree_edit ?? false;
  const canToggleEnabled =
    isAdmin && !savingPerms && (!hasLocalBlock ? !localKnownMissing : localEnabled);
  const canToggleAutonomous =
    isAdmin && !savingPerms && (!hasLocalBlock ? !localKnownMissing : localAutonomous);
  const effectiveAutoMerge = settings?.auto_merge === true;
  const effectiveToolchains = useMemo(
    () => resolveEffectiveToolchains(settings).active,
    [settings],
  );
  const hasAnyOverride =
    settings?.enabled != null ||
    settings?.allow_agent_worktree_edit != null ||
    settings?.max_permission_profile != null ||
    settings?.allowed_agents != null ||
    Boolean(settings?.lead_agent) ||
    settings?.auto_merge != null ||
    settings?.verify_suites != null ||
    settings?.toolchains != null ||
    settings?.allowed_commands != null ||
    settings?.build_priority != null ||
    settings?.daily_stall_wakeup_cap != null;

  const tabDots = useMemo(
    () =>
      resolveProjectDetailTabDots({
        metaDirty,
        effectiveAutoMerge,
        activeAutopilotsCount,
        memoryNeedsReviewCount: memoryCounts?.needs_review ?? 0,
        verifySuitesCount: settings?.verify_suites?.length ?? 0,
      }),
    [
      metaDirty,
      effectiveAutoMerge,
      activeAutopilotsCount,
      memoryCounts?.needs_review,
      settings?.verify_suites?.length,
    ],
  );

  const dotColorForTone = (tone: ProjectDetailTabDotTone): string | null => {
    if (tone === 'warning') return colors.warning;
    if (tone === 'success') return colors.success;
    if (tone === 'accent') return colors.accent;
    return null;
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
          flexWrap: 'wrap',
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Back to Projects"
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
          <Text style={[typography.headline, { color: colors.accent }]}>Projects</Text>
        </Pressable>

        {isActive ? (
          <Badge label="Active Project" tone="accent" icon="check" />
        ) : (
          <Pressable
            accessibilityRole="button"
            onPress={() => void selectProject(project.slug)}
            style={({ pressed }) => ({
              minHeight: 34,
              paddingHorizontal: spacing.md,
              borderRadius: radius.full,
              justifyContent: 'center',
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              Switch to Project
            </Text>
          </Pressable>
        )}
      </View>

      {/* Pinned Project Overview & Sync Actions */}
      <SettingsSectionCard>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
          }}
        >
          <View
            style={{
              flex: 1,
              minWidth: 180,
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.sm + 4,
            }}
          >
            {isAdmin ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Edit project icon for ${project.name}`}
                accessibilityHint="Tap to change or generate a project icon"
                onPress={() => {
                  if (Platform.OS !== 'web') {
                    void Haptics.selectionAsync().catch(() => {});
                  }
                  setIconEditorOpen(true);
                }}
                style={({ pressed }) => ({
                  position: 'relative',
                  opacity: pressed ? 0.8 : 1,
                })}
              >
                <ProjectIcon
                  slug={project.slug}
                  name={project.name}
                  iconUrl={project.icon_url}
                  size={48}
                />
                <View
                  style={{
                    position: 'absolute',
                    right: -4,
                    bottom: -4,
                    width: 20,
                    height: 20,
                    borderRadius: 10,
                    backgroundColor: colors.surfaceRaised,
                    borderWidth: 1.5,
                    borderColor: colors.surface,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <Icon name="edit" size={10} color={colors.textSecondary} />
                </View>
              </Pressable>
            ) : (
              <ProjectIcon
                slug={project.slug}
                name={project.name}
                iconUrl={project.icon_url}
                size={48}
              />
            )}

            <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
              <Text style={[typography.title, { color: colors.text, fontSize: 19 }]}>
                {project.name}
              </Text>
              <Text selectable style={[typography.mono, { color: colors.textMuted, fontSize: 12 }]}>
                {project.repo ? `${project.repo} · ${project.slug}` : project.slug}
              </Text>
            </View>
          </View>

          <Pressable
            accessibilityRole="button"
            disabled={syncingGitHub}
            onPress={() => void syncGitHub(project.slug)}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              minHeight: 38,
              paddingHorizontal: spacing.md,
              borderRadius: radius.md,
              backgroundColor: colors.accent,
              opacity: syncingGitHub ? 0.55 : pressed ? 0.8 : 1,
            })}
          >
            {syncingGitHub ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Syncing GitHub" />
            ) : (
              <Icon name="refresh" size={15} color={colors.onAccent} />
            )}
            <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '600' }]}>
              Sync GitHub PRs
            </Text>
          </Pressable>
        </View>

        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
          <Badge
            label={
              project.repo
                ? `GitHub · ${project.repo}`
                : isActive && bridges.github.connected
                  ? `GitHub · ${bridges.github.repo || 'connected'}`
                  : 'GitHub · unlinked'
            }
            tone={project.repo || (isActive && bridges.github.connected) ? 'success' : 'muted'}
            icon="code-branch"
          />
          {isActive && mainChecksBadge ? (
            <Badge
              label={mainChecksBadge.badgeLabel}
              tone={mainChecksBadge.tone}
              icon={mainChecksBadge.icon}
            />
          ) : null}
          {project.discord_channel_id ? (
            <Badge
              label={`Discord · ${project.discord_channel_id}`}
              tone={isActive && bridges.discord.connected ? 'accent' : 'neutral'}
              icon="hash"
            />
          ) : null}
          <Badge label={`Branch · ${project.default_branch || 'main'}`} tone="neutral" />
          {effectiveAutoMerge ? (
            <Badge label="Auto-Merge ON" tone="warning" icon="shield" />
          ) : null}
          {settings?.verify_suites && settings.verify_suites.length > 0 ? (
            <Badge
              label={`${settings.verify_suites.length} verify ${settings.verify_suites.length === 1 ? 'suite' : 'suites'}`}
              tone="success"
              icon="check"
            />
          ) : null}
        </View>
      </SettingsSectionCard>

      {/* 4-Tab Segmented Switcher */}
      <View
        accessibilityRole="tablist"
        accessibilityLabel="Project settings categories"
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          gap: 3,
          padding: 3,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          backgroundColor: colors.canvas,
          borderWidth: 1,
          borderColor: colors.border,
        }}
      >
        {PROJECT_DETAIL_TABS.map((tab) => {
          const selected = activeTab === tab.key;
          const dotColor = dotColorForTone(tabDots[tab.key]);
          return (
            <Pressable
              key={tab.key}
              accessibilityRole="tab"
              accessibilityState={{ selected }}
              onPress={() => handleSelectTab(tab.key)}
              style={({ pressed }) => ({
                flexGrow: 1,
                flexShrink: 1,
                minHeight: 38,
                paddingHorizontal: spacing.sm,
                borderRadius: radius.sm,
                borderCurve: 'continuous',
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'center',
                gap: 5,
                backgroundColor: selected ? colors.accentSoft : 'transparent',
                borderWidth: 1,
                borderColor: selected ? colors.accentBorder : 'transparent',
                opacity: pressed && !selected ? 0.78 : 1,
              })}
            >
              {dotColor ? (
                <View
                  style={{
                    width: 6,
                    height: 6,
                    borderRadius: 3,
                    backgroundColor: dotColor,
                  }}
                />
              ) : null}
              <Text
                numberOfLines={1}
                adjustsFontSizeToFit
                minimumFontScale={0.85}
                style={[
                  typography.caption,
                  {
                    color: selected ? colors.accent : colors.textSecondary,
                    fontWeight: selected ? '700' : '500',
                    fontSize: 12.5,
                  },
                ]}
              >
                {tab.label}
              </Text>
            </Pressable>
          );
        })}
      </View>

      {/* Active Category Panel */}
      {activeTab === 'general' ? (
        <ProjectGeneralTab
          project={project}
          isAdmin={isAdmin}
          name={name}
          onChangeName={setName}
          defaultBranch={defaultBranch}
          onChangeDefaultBranch={setDefaultBranch}
          repo={repo}
          onChangeRepo={setRepo}
          discordChannelId={discordChannelId}
          onChangeDiscordChannelId={setDiscordChannelId}
          goal={goal}
          onChangeGoal={setGoal}
          conventions={conventions}
          onChangeConventions={setConventions}
          codepathsText={codepathsText}
          onChangeCodepathsText={setCodepathsText}
          metaDirty={metaDirty}
          savingMeta={savingMeta}
          onSaveMeta={() => void handleSaveMeta()}
          onCopyCodepath={(cp) => void copyText(cp, 'Copied codepath')}
          onOpenMembers={onOpenMembers}
        />
      ) : null}

      {activeTab === 'permissions' ? (
        <ProjectPermissionsTab
          project={project}
          settings={settings}
          isAdmin={isAdmin}
          savingPerms={savingPerms}
          hasAnyOverride={hasAnyOverride}
          hasLocalBlock={hasLocalBlock}
          localKnownMissing={localKnownMissing}
          localEnabled={localEnabled}
          localAutonomous={localAutonomous}
          localLead={localLead}
          effectiveEnabled={effectiveEnabled}
          effectiveAutonomous={effectiveAutonomous}
          effectiveAutoMerge={effectiveAutoMerge}
          canToggleEnabled={canToggleEnabled}
          canToggleAutonomous={canToggleAutonomous}
          confirmAutoMergeOpen={confirmAutoMergeOpen}
          onChangeConfirmAutoMergeOpen={setConfirmAutoMergeOpen}
          agentIds={agentIds}
          allowedAgentsOverride={allowedAgentsOverride}
          effectiveAllowedAgents={effectiveAllowedAgents}
          anyBlockedByAgentAllowlist={anyBlockedByAgentAllowlist}
          leadCandidateAgents={leadCandidateAgents}
          onPatchPerms={patchPerms}
          onToggleAllowedAgent={toggleAllowedAgent}
          onOpenDispatchConfig={onOpenDispatchConfig}
        />
      ) : null}

      {activeTab === 'automations' ? (
        <View style={{ gap: spacing.md }}>
          <SettingsGroup
            title="Workflows & Intelligence"
            footer="Configure deterministic autopilot workflows, per-phase models, trusted SKILL.md playbooks, and project memory."
          >
            <SettingsRow
              isFirst
              icon="sparkles"
              iconTone={activeAutopilotsCount > 0 ? 'accent' : 'neutral'}
              title="Autopilots"
              subtitle={
                totalAutopilotsCount > 0
                  ? `${activeAutopilotsCount} active of ${totalAutopilotsCount} ${totalAutopilotsCount === 1 ? 'rule' : 'rules'}`
                  : 'Deterministic event-driven & scheduled workflows'
              }
              badge={
                activeAutopilotsCount > 0
                  ? { label: `${activeAutopilotsCount} active`, tone: 'accent' }
                  : undefined
              }
              showChevron
              onPress={onOpenAutopilots}
              accessibilityLabel={`Configure Autopilots for ${project.name}`}
            />
            <SettingsRow
              icon="hub"
              iconTone={modelOverridesCount > 0 ? 'accent' : 'neutral'}
              title="Model Routing"
              subtitle={
                modelOverridesCount > 0
                  ? `${modelOverridesCount} per-phase ${modelOverridesCount === 1 ? 'override' : 'overrides'} active`
                  : 'Validated models & effort for planning, coding, and reviews'
              }
              badge={
                modelOverridesCount > 0
                  ? { label: `${modelOverridesCount} set`, tone: 'accent' }
                  : undefined
              }
              showChevron
              onPress={onOpenModelRouting}
              accessibilityLabel={`Configure Model Routing for ${project.name}`}
            />
            <SettingsRow
              icon="file"
              iconTone={skillsSummary && skillsSummary.active > 0 ? 'accent' : 'neutral'}
              title="Skills"
              subtitle={
                skillsSummary && skillsSummary.total > 0
                  ? `${skillsSummary.active} active of ${skillsSummary.total} ${skillsSummary.total === 1 ? 'playbook' : 'playbooks'} (admin & default branch)`
                  : 'Trusted SKILL.md playbooks injected into matching turn modes'
              }
              badge={
                skillsSummary && skillsSummary.active > 0
                  ? { label: `${skillsSummary.active} active`, tone: 'accent' }
                  : undefined
              }
              showChevron
              onPress={onOpenSkills}
              accessibilityLabel={`Configure Skills for ${project.name}`}
            />
            <SettingsRow
              icon="layers"
              iconTone={
                memoryCounts && memoryCounts.needs_review > 0
                  ? 'warning'
                  : memoryCounts && memoryCounts.pinned + memoryCounts.ambient > 0
                    ? 'accent'
                    : 'neutral'
              }
              title="Memory"
              subtitle={formatMemorySummaryLine(memoryCounts)}
              badge={
                memoryCounts && memoryCounts.needs_review > 0
                  ? { label: `${memoryCounts.needs_review} to review`, tone: 'warning' }
                  : memoryCounts && memoryCounts.pinned > 0
                    ? { label: `${memoryCounts.pinned} pinned`, tone: 'accent' }
                    : undefined
              }
              showChevron
              onPress={onOpenMemory}
              accessibilityLabel={`Configure Memory for ${project.name}`}
            />
          </SettingsGroup>

          <ProjectHooksCard projectSlug={project.slug} />

          {isAdmin ? (
            <TaskSyncCard
              key={project.slug}
              projectSlug={project.slug}
              config={settings?.task_sync ?? null}
              saving={savingPerms}
              onSave={(next) => patchPerms({ task_sync: next })}
            />
          ) : null}
        </View>
      ) : null}

      {activeTab === 'build' ? (
        <ProjectBuildTab
          project={project}
          settings={settings}
          effectiveToolchains={effectiveToolchains}
          activeBuildPriority={activeBuildPriority}
          localBuildPriority={localBuildPriority}
          isAdmin={isAdmin}
          savingPerms={savingPerms}
          onPatchPerms={patchPerms}
          onSelectBuildPriority={handleSelectBuildPriority}
        />
      ) : null}

      <ProjectIconEditorModal
        visible={iconEditorOpen}
        project={project}
        onClose={() => setIconEditorOpen(false)}
      />
    </View>
  );
}
