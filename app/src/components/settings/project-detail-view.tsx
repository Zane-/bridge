import * as Haptics from 'expo-haptics';
import React, { useEffect, useMemo, useState } from 'react';
import {
  Platform,
  Pressable,
  Text,
  View,
} from 'react-native';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ProjectIcon } from '@/components/project-icon';
import { formatDefaultBranchChecksBadge } from '@/lib/default-branch-checks';
import { formatRelativeTime } from '@/lib/format';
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

import { ProjectIconEditorModal } from './project-icon-editor-modal';
import { ProjectToolchainsCard, resolveEffectiveToolchains } from './project-toolchains-card';
import { SettingsGroup, SettingsRow, SettingsSectionCard } from './settings-primitives';
import { TaskSyncCard } from './task-sync-card';
import { VerifySuitesEditor } from './verify-suites-editor';

const BUILD_PRIORITY_OPTIONS: {
  id: BuildPriority;
  label: string;
  niceLabel: string;
}[] = [
  { id: 'high', label: 'High', niceLabel: 'nice +4' },
  { id: 'normal', label: 'Normal', niceLabel: 'nice +10' },
  { id: 'low', label: 'Low', niceLabel: 'nice +15' },
];

function OptionPill({
  label,
  selected,
  disabled,
  onPress,
}: {
  label: string;
  selected: boolean;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: 6,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: selected ? colors.accentBorder : colors.border,
        backgroundColor: selected
          ? colors.accentSoft
          : pressed
            ? colors.surfaceRaised
            : colors.canvas,
        opacity: disabled ? 0.5 : 1,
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
        {label}
      </Text>
    </Pressable>
  );
}

export function ProjectDetailView({
  project,
  settings,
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
        if (cancelled) return;
        setSkillsSummary(summarizeEffectiveSkills(res.skills));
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
        if (cancelled) return;
        const normalized = normalizeProjectMemoriesResponse(res, project.slug);
        setMemoryCounts(normalized.counts);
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
  const mainChecksBadge = useMemo(
    () => formatDefaultBranchChecksBadge(bridges.github.main_checks),
    [bridges.github.main_checks],
  );
  const totalAutopilotsCount = useMemo(
    () =>
      autopilots.filter((r) => r.project_slug.toLowerCase() === project.slug.toLowerCase()).length,
    [autopilots, project.slug],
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

  // Sync form state whenever switching between projects or receiving fresh server updates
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
    return row.allowed_projects.some(
      (p) => p.toLowerCase() === project.slug.toLowerCase(),
    );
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
    if (
      currentlyAllowed &&
      settings?.lead_agent &&
      settings.lead_agent.toLowerCase() === lower
    ) {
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
        if (repoDirty) {
          payload.repo = repo.trim();
        }
        if (defaultBranchDirty) {
          payload.default_branch = defaultBranch.trim() || 'main';
        }
        if (codepathsDirty) {
          payload.codepaths = parsedCodepaths;
        }
      }
      await upsertProject(payload);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to save project details', 'danger');
    } finally {
      setSavingMeta(false);
    }
  };

  const inputStyle = {
    minHeight: 40,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };
  const readOnlyInputStyle = {
    ...inputStyle,
    backgroundColor: colors.surfaceMuted,
    color: colors.textSecondary,
    opacity: 0.78,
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
  const canToggleEnabled = isAdmin && !savingPerms && (!hasLocalBlock ? !localKnownMissing : localEnabled);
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
    settings?.build_priority != null;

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

      {isAdmin ? (
        <SettingsGroup title="People">
          <SettingsRow
            isFirst
            icon="hub"
            iconTone="success"
            title="Members & invites"
            subtitle="Invite collaborators, set roles and choose who can give your agents work"
            showChevron
            onPress={onOpenMembers}
            accessibilityLabel={`Manage members of ${project.name}`}
          />
        </SettingsGroup>
      ) : null}

      {/* Project Overview & Sync Actions */}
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

      {/* Permissions & Auto-Dispatch Controls */}
      <SettingsSectionCard>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Icon name="shield" size={16} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.text }]}>
              Permissions & Auto-Dispatch
            </Text>
          </View>
          {savingPerms ? (
            <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Saving permissions" />
          ) : hasAnyOverride ? (
            <Badge label="Live Override" tone="accent" />
          ) : (
            <Badge label="Using dispatch.toml" tone="muted" />
          )}
        </View>

        <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
          {localKnownMissing
            ? `Not configured in dispatch.toml yet — add a [projects.${project.slug}] block in dispatch.toml to enable auto-dispatch.`
            : isAdmin
              ? 'Changes apply live on the next message without restarting the Hub. Overrides can narrow dispatch.toml permissions and never widen local security caps.'
              : 'Read-only view — sign in as an admin to change project permissions.'}
        </Text>

        {isAdmin && onOpenDispatchConfig ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Open dispatch.toml editor"
            onPress={onOpenDispatchConfig}
            style={({ pressed }) => ({
              alignSelf: 'flex-start',
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              paddingHorizontal: spacing.sm + 2,
              paddingVertical: 6,
              borderRadius: radius.sm,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
              opacity: pressed ? 0.78 : 1,
            })}
          >
            <Icon name="settings" size={13} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
              Edit dispatch.toml
            </Text>
            <Icon name="chevron-right" size={12} color={colors.accent} />
          </Pressable>
        ) : null}

        {/* Auto-Dispatch Enabled */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.md,
            paddingTop: spacing.xs,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Auto-dispatch enabled
              </Text>
              {hasLocalBlock && !localEnabled ? (
                <Badge label="Off in toml" tone="muted" />
              ) : settings?.enabled == null ? (
                <Badge label="toml default" tone="muted" />
              ) : null}
            </View>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {hasLocalBlock && !localEnabled
                ? 'Disabled in dispatch.toml — enable locally first (live overrides can only narrow)'
                : 'Allow Bridge to wake agents automatically on mentions in this project'}
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            {isAdmin && settings?.enabled != null ? (
              <Pressable
                accessibilityRole="button"
                disabled={savingPerms}
                onPress={() => void patchPerms({ enabled: null })}
                style={{ paddingHorizontal: 6, paddingVertical: 4 }}
              >
                <Text style={[typography.caption, { color: colors.textMuted }]}>Reset</Text>
              </Pressable>
            ) : null}
            <BridgeSwitch
              value={effectiveEnabled}
              disabled={!canToggleEnabled}
              onValueChange={(next) => void patchPerms({ enabled: next })}
            />
          </View>
        </View>

        {/* Autonomous Mode (allow_agent_worktree_edit) */}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.md,
            paddingTop: spacing.sm,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Autonomous mode (agent-to-agent edits)
              </Text>
              {hasLocalBlock && !localAutonomous ? (
                <Badge label="Off in toml" tone="muted" />
              ) : settings?.allow_agent_worktree_edit == null ? (
                <Badge label="toml default" tone="muted" />
              ) : null}
            </View>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {hasLocalBlock && !localAutonomous
                ? 'Disabled in dispatch.toml — set allow_agent_worktree_edit = true locally first'
                : 'Let peer agent @mentions and wakeups edit isolated worktrees (PR merges require human approval unless Auto-Merge is enabled below)'}
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            {isAdmin && settings?.allow_agent_worktree_edit != null ? (
              <Pressable
                accessibilityRole="button"
                disabled={savingPerms}
                onPress={() => void patchPerms({ allow_agent_worktree_edit: null })}
                style={{ paddingHorizontal: 6, paddingVertical: 4 }}
              >
                <Text style={[typography.caption, { color: colors.textMuted }]}>Reset</Text>
              </Pressable>
            ) : null}
            <BridgeSwitch
              value={effectiveAutonomous}
              disabled={!canToggleAutonomous}
              onValueChange={(next) => void patchPerms({ allow_agent_worktree_edit: next })}
            />
          </View>
        </View>

        {/* Auto-Merge Reviewed PRs (admin opt-in, confirm-gated) */}
        <View
          style={{
            gap: spacing.sm,
            paddingTop: spacing.sm,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.md,
            }}
          >
            <View style={{ flex: 1, gap: 2 }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Auto-merge reviewed PRs
                </Text>
                <Badge
                  label={effectiveAutoMerge ? 'Enabled' : 'Off · card required'}
                  tone={effectiveAutoMerge ? 'warning' : 'muted'}
                />
              </View>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Let agents merge via hub-enforced cross-model review without waiting on a human approval card. Requires an exact-head approval from a different model family, no open change requests, and checks not failing/pending. Pausing dispatch suspends auto-merge; every merge is audited to #merges.
              </Text>
            </View>
            <BridgeSwitch
              value={effectiveAutoMerge || confirmAutoMergeOpen}
              disabled={!isAdmin || savingPerms}
              tone="warning"
              onValueChange={(next) => {
                if (next) {
                  setConfirmAutoMergeOpen(true);
                } else {
                  setConfirmAutoMergeOpen(false);
                  if (effectiveAutoMerge) {
                    void patchPerms({ auto_merge: null });
                  }
                }
              }}
            />
          </View>

          {confirmAutoMergeOpen && !effectiveAutoMerge && isAdmin ? (
            <View
              style={{
                padding: spacing.md,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                backgroundColor: colors.warningSoft,
                borderWidth: 1,
                borderColor: colors.warningBorder,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                <Icon name="alert" size={15} color={colors.warning} />
                <Text style={[typography.subhead, { color: colors.warning, fontWeight: '700' }]}>
                  {`Enable autonomous merges for ${project.name}?`}
                </Text>
              </View>
              <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                Agents will be able to merge PRs pinned to the exact reviewed head SHA without a human approval card once an opposite-model reviewer approves and checks are not failing/pending. Branch protection still applies, pausing dispatch suspends auto-merge, and you can turn this off anytime.
              </Text>
              <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
                <Pressable
                  accessibilityRole="button"
                  disabled={savingPerms}
                  onPress={() => setConfirmAutoMergeOpen(false)}
                  style={({ pressed }) => ({
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    justifyContent: 'center',
                    borderWidth: 1,
                    borderColor: colors.border,
                    backgroundColor: colors.surface,
                    opacity: pressed ? 0.78 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Cancel
                  </Text>
                </Pressable>
                <Pressable
                  accessibilityRole="button"
                  disabled={savingPerms}
                  onPress={() => {
                    setConfirmAutoMergeOpen(false);
                    void patchPerms({ auto_merge: true });
                  }}
                  style={({ pressed }) => ({
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    justifyContent: 'center',
                    backgroundColor: colors.warning,
                    opacity: savingPerms ? 0.5 : pressed ? 0.82 : 1,
                  })}
                >
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Enable Auto-Merge
                  </Text>
                </Pressable>
              </View>
            </View>
          ) : null}
        </View>

        {/* Permission Profile Cap */}
        <View
          style={{
            gap: spacing.xs,
            paddingTop: spacing.sm,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
            Max permission profile
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Cap every dispatched turn on this project to Read &amp; Reply or Worktree Edit
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, paddingTop: 2 }}>
            <OptionPill
              label="Default (toml)"
              selected={settings?.max_permission_profile == null}
              disabled={!isAdmin || savingPerms}
              onPress={() => void patchPerms({ max_permission_profile: null })}
            />
            <OptionPill
              label="Read & Reply"
              selected={settings?.max_permission_profile === 'read_review_reply'}
              disabled={!isAdmin || savingPerms}
              onPress={() => void patchPerms({ max_permission_profile: 'read_review_reply' })}
            />
            <OptionPill
              label="Worktree Edit"
              selected={settings?.max_permission_profile === 'worktree_edit'}
              disabled={!isAdmin || savingPerms}
              onPress={() => void patchPerms({ max_permission_profile: 'worktree_edit' })}
            />
          </View>
        </View>

        {/* Build Priority & CPU */}
        <View
          style={{
            gap: spacing.xs,
            paddingTop: spacing.sm,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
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
                gap: spacing.xs,
                flexWrap: 'wrap',
                flex: 1,
                minWidth: 0,
              }}
            >
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Build Priority &amp; CPU
              </Text>
              {settings?.build_priority != null ? (
                <Badge label="Override" tone="accent" />
              ) : localBuildPriority ? (
                <Badge label="toml default" tone="muted" />
              ) : (
                <Badge label="Default" tone="muted" />
              )}
            </View>
            {isAdmin && settings?.build_priority != null ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Reset build priority to default"
                disabled={savingPerms}
                onPress={() => handleSelectBuildPriority(null)}
                style={{ paddingHorizontal: 6, paddingVertical: 4 }}
              >
                <Text style={[typography.caption, { color: colors.textMuted }]}>Reset</Text>
              </Pressable>
            ) : null}
          </View>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Controls build queue ordering and OS CPU priority so builds never starve the Bridge Hub.
          </Text>
          <View
            accessibilityRole="radiogroup"
            accessibilityLabel="Build Priority and CPU"
            style={{
              flexDirection: 'row',
              backgroundColor: colors.canvas,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              padding: 3,
              gap: 3,
              borderWidth: 1,
              borderColor: colors.border,
              marginTop: 2,
            }}
          >
            {BUILD_PRIORITY_OPTIONS.map((option) => {
              const active = activeBuildPriority === option.id;
              return (
                <Pressable
                  key={option.id}
                  accessibilityRole="radio"
                  accessibilityState={{ selected: active, disabled: !isAdmin || savingPerms }}
                  disabled={!isAdmin || savingPerms}
                  onPress={() => handleSelectBuildPriority(option.id)}
                  style={({ pressed }) => ({
                    flex: 1,
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: 1,
                    minHeight: 42,
                    paddingHorizontal: spacing.xs,
                    paddingVertical: 5,
                    borderRadius: radius.sm,
                    borderCurve: 'continuous',
                    backgroundColor: active ? colors.accentSoft : 'transparent',
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : 'transparent',
                    opacity: !isAdmin ? 0.72 : savingPerms && !active ? 0.6 : pressed && !active ? 0.72 : 1,
                  })}
                >
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.caption,
                      {
                        color: active ? colors.accent : colors.textSecondary,
                        fontWeight: active ? '700' : '600',
                      },
                    ]}
                  >
                    {option.label}
                  </Text>
                  <Text
                    numberOfLines={1}
                    style={[
                      typography.mono,
                      {
                        fontSize: 10,
                        lineHeight: 13,
                        color: active ? colors.accent : colors.textMuted,
                      },
                    ]}
                  >
                    {option.niceLabel}
                  </Text>
                </Pressable>
              );
            })}
          </View>
        </View>

        {/* Allowed Agents */}
        {agentIds.length > 0 ? (
          <View
            style={{
              gap: spacing.xs,
              paddingTop: spacing.sm,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
              }}
            >
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Allowed agents
              </Text>
              {isAdmin && (allowedAgentsOverride !== null || anyBlockedByAgentAllowlist) ? (
                <Pressable
                  accessibilityRole="button"
                  disabled={savingPerms}
                  onPress={() => void patchPerms({ allowed_agents: null })}
                >
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                    Reset to all
                  </Text>
                </Pressable>
              ) : null}
            </View>
            {anyBlockedByAgentAllowlist ? (
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Dimmed agents don&apos;t include this project in their allowed projects yet — tap one to allow it here.
              </Text>
            ) : null}
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {agentIds.map((agentId) => {
                const selected = effectiveAllowedAgents.some(
                  (a) => a.toLowerCase() === agentId.toLowerCase(),
                );
                return (
                  <OptionPill
                    key={agentId}
                    label={`@${agentId}`}
                    selected={selected}
                    disabled={!isAdmin || savingPerms}
                    onPress={() => toggleAllowedAgent(agentId)}
                  />
                );
              })}
            </View>
          </View>
        ) : null}

        {/* Lead Agent for @all Triage */}
        {leadCandidateAgents.length > 0 ? (
          <View
            style={{
              gap: spacing.xs,
              paddingTop: spacing.sm,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
              Triage lead for @all
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              When set, @all-only messages wake just the lead agent to answer or hand off (Default inherits dispatch.toml)
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs, paddingTop: 2 }}>
              <OptionPill
                label={localLead ? `Default (@${localLead})` : 'Default (toml)'}
                selected={!settings?.lead_agent}
                disabled={!isAdmin || savingPerms}
                onPress={() => void patchPerms({ lead_agent: null })}
              />
              {leadCandidateAgents.map((agentId) => (
                <OptionPill
                  key={agentId}
                  label={`@${agentId}`}
                  selected={
                    Boolean(settings?.lead_agent) &&
                    settings?.lead_agent?.toLowerCase() === agentId.toLowerCase()
                  }
                  disabled={!isAdmin || savingPerms}
                  onPress={() => void patchPerms({ lead_agent: agentId })}
                />
              ))}
            </View>
          </View>
        ) : null}

        {settings?.updated_at ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            {`Updated ${formatRelativeTime(settings.updated_at)}${settings.updated_by ? ` by ${settings.updated_by}` : ''}`}
          </Text>
        ) : null}
      </SettingsSectionCard>

      {/* Per-Project Toolchains & Allowed Commands */}
      <ProjectToolchainsCard
        projectName={project.name}
        settings={settings}
        isAdmin={isAdmin}
        saving={savingPerms}
        hasVerifySuites={(settings?.verify_suites?.length ?? 0) > 0}
        onPatch={patchPerms}
      />

      {/* Project Model Routing & Autopilots Submenu Entries */}
      <SettingsGroup
        title="Automation & Models"
        footer="Configure per-phase models & effort levels (plan, build, review) and event-driven automation rules for this project."
      >
        <SettingsRow
          isFirst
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
        <SettingsRow
          icon="sparkles"
          iconTone={activeAutopilotsCount > 0 ? 'accent' : 'neutral'}
          title="Autopilots"
          subtitle={
            totalAutopilotsCount > 0
              ? `${activeAutopilotsCount} active of ${totalAutopilotsCount} ${totalAutopilotsCount === 1 ? 'rule' : 'rules'}`
              : 'Event-driven rules & one-tap automation recipes'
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
      </SettingsGroup>

      {/* Admin-Defined Hub Verification Suites */}
      <VerifySuitesEditor
        suites={settings?.verify_suites ?? []}
        projectName={project.name}
        activeToolchains={effectiveToolchains}
        isAdmin={isAdmin}
        saving={savingPerms}
        onSaveSuites={(next) => patchPerms({ verify_suites: next })}
      />

      {/* Task file sync runs a command on the Hub, so only the admin sees it */}
      {isAdmin ? (
        // Keyed, so a late answer about the previous project never shows under this one.
        <TaskSyncCard
          key={project.slug}
          projectSlug={project.slug}
          config={settings?.task_sync ?? null}
          saving={savingPerms}
          onSave={(next) => patchPerms({ task_sync: next })}
        />
      ) : null}

      {/* Project Metadata & Codepaths Editor */}
      <SettingsSectionCard>
        <View style={{ gap: 4 }}>
          <Text style={[typography.headline, { color: colors.text }]}>
            Project Details &amp; Codepaths
          </Text>
          {!isAdmin ? (
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              Default branch, GitHub repo, and codepaths are admin-only and shown read-only. You can still update the other fields.
            </Text>
          ) : null}
        </View>

        <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
          <View style={{ flex: 1, minWidth: 160, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Name
            </Text>
            <BridgeTextInput
              value={name}
              onChangeText={setName}
              editable={!savingMeta}
              style={[typography.body, inputStyle]}
            />
          </View>
          <View style={{ flex: 1, minWidth: 120, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              {isAdmin ? 'Default Branch' : 'Default Branch (Admin only)'}
            </Text>
            <BridgeTextInput
              value={defaultBranch}
              onChangeText={setDefaultBranch}
              autoCapitalize="none"
              autoCorrect={false}
              editable={isAdmin && !savingMeta}
              style={[typography.mono, isAdmin ? inputStyle : readOnlyInputStyle]}
            />
          </View>
        </View>

        <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
          <View style={{ flex: 1, minWidth: 160, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              {isAdmin ? 'GitHub Repo' : 'GitHub Repo (Admin only)'}
            </Text>
            <BridgeTextInput
              value={repo}
              onChangeText={setRepo}
              placeholder={isAdmin ? 'owner/repo' : 'Not configured'}
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={isAdmin && !savingMeta}
              style={[typography.mono, isAdmin ? inputStyle : readOnlyInputStyle]}
            />
          </View>
          <View style={{ flex: 1, minWidth: 140, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Discord Channel ID
            </Text>
            <BridgeTextInput
              value={discordChannelId}
              onChangeText={setDiscordChannelId}
              placeholder="Optional"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={!savingMeta}
              style={[typography.mono, inputStyle]}
            />
          </View>
        </View>

        <View style={{ gap: 5 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            Goal
          </Text>
          <BridgeTextInput
            value={goal}
            onChangeText={setGoal}
            multiline
            editable={!savingMeta}
            style={[typography.body, inputStyle, { minHeight: 64, textAlignVertical: 'top' }]}
          />
        </View>

        <View style={{ gap: 5 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            Conventions
          </Text>
          <BridgeTextInput
            value={conventions}
            onChangeText={setConventions}
            multiline
            editable={!savingMeta}
            style={[typography.body, inputStyle, { minHeight: 64, textAlignVertical: 'top' }]}
          />
        </View>

        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            {isAdmin ? 'Codepaths (one per line)' : 'Codepaths (Admin only)'}
          </Text>
          <BridgeTextInput
            value={codepathsText}
            onChangeText={setCodepathsText}
            placeholder={isAdmin ? undefined : 'Not configured'}
            placeholderTextColor={colors.textMuted}
            autoCapitalize="none"
            autoCorrect={false}
            multiline
            editable={isAdmin && !savingMeta}
            style={[
              typography.mono,
              isAdmin ? inputStyle : readOnlyInputStyle,
              { minHeight: 58, textAlignVertical: 'top' },
            ]}
          />
          {project.codepaths.length > 0 ? (
            <View style={{ gap: 6, paddingTop: 2 }}>
              {project.codepaths.map((cp) => (
                <Pressable
                  key={cp}
                  onPress={() => void copyText(cp, 'Copied codepath')}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.sm,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.xs + 2,
                    borderRadius: radius.sm,
                    backgroundColor: colors.codeBg,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text
                    selectable
                    numberOfLines={1}
                    style={[typography.mono, { color: colors.textSecondary, flex: 1, fontSize: 12 }]}
                  >
                    {cp}
                  </Text>
                  <Icon name="copy" size={14} color={colors.textMuted} />
                </Pressable>
              ))}
            </View>
          ) : null}
        </View>

        <View style={{ flexDirection: 'row', justifyContent: 'flex-end' }}>
          <Pressable
            accessibilityRole="button"
            disabled={!metaDirty || savingMeta || !name.trim()}
            onPress={() => void handleSaveMeta()}
            style={({ pressed }) => ({
              minHeight: 40,
              paddingHorizontal: spacing.lg,
              borderRadius: radius.md,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              backgroundColor: colors.accent,
              opacity: !metaDirty || savingMeta || !name.trim() ? 0.45 : pressed ? 0.82 : 1,
            })}
          >
            {savingMeta ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving settings" />
            ) : (
              <Icon name="check" size={15} color={colors.onAccent} />
            )}
            <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
              Save Changes
            </Text>
          </Pressable>
        </View>
      </SettingsSectionCard>

      <ProjectIconEditorModal
        visible={iconEditorOpen}
        project={project}
        onClose={() => setIconEditorOpen(false)}
      />
    </View>
  );
}
