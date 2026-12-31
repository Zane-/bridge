import React, { useMemo, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { AutopilotsView } from '@/components/autopilots-view';
import { Icon } from '@/components/icon';
import { ProjectIcon } from '@/components/project-icon';
import {
  DEFAULT_PROJECT_DETAIL_TAB,
  resolveDetailTabForProject,
  type ProjectDetailTabKey,
} from '@/lib/project-detail-tabs';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Project, ProjectDispatchSettings } from '@/types/bridge';

import { ProjectCreateForm } from './project-create-form';
import { ProjectDetailView } from './project-detail-view';
import { ProjectMembersView } from './project-members-view';
import { ProjectMemoryView } from './project-memory-view';
import { ProjectModelRoutingView } from './project-model-routing-view';
import { ProjectSkillsView } from './project-skills-view';
import { SettingsGroup, SettingsRow, SettingsSectionCard } from './settings-primitives';

type ProjectsSubView =
  | { kind: 'list' }
  | { kind: 'create' }
  | { kind: 'detail'; slug: string }
  | { kind: 'autopilots'; slug: string }
  | { kind: 'model_routing'; slug: string }
  | { kind: 'skills'; slug: string }
  | { kind: 'memory'; slug: string }
  | { kind: 'members'; slug: string };

function buildProjectSubtitle(
  project: Project,
  settings?: ProjectDispatchSettings,
): string {
  const parts: string[] = [];
  if (project.repo) parts.push(project.repo);
  else parts.push(project.slug);

  const hasLocal = settings?.local != null;
  const effectiveEnabled = hasLocal
    ? settings!.local!.enabled && (settings?.enabled ?? true)
    : settings?.local === null
      ? false
      : settings?.enabled ?? null;
  const effectiveAuto = hasLocal
    ? settings!.local!.allow_agent_worktree_edit && (settings?.allow_agent_worktree_edit ?? true)
    : settings?.local === null
      ? false
      : settings?.allow_agent_worktree_edit ?? null;
  const effectiveLead = settings?.lead_agent || settings?.local?.lead_agent || null;

  if (effectiveEnabled === false) {
    parts.push('Dispatch off');
  } else if (effectiveAuto === true) {
    parts.push('Autonomous');
  }

  if (settings?.auto_merge === true) {
    parts.push('Auto-merge');
  }

  if (settings?.max_permission_profile === 'read_review_reply') {
    parts.push('Read-only cap');
  }

  if (effectiveLead) {
    parts.push(`Lead: @${effectiveLead}`);
  }

  return parts.join(' · ');
}

export function ProjectSettingsSection({
  onOpenDispatchConfig,
}: {
  onOpenDispatchConfig?: () => void;
} = {}) {
  const { colors } = useAppTheme();
  const { projects, activeProjectSlug, projectDispatchSettings } = useBridgeStore();
  const [subView, setSubView] = useState<ProjectsSubView>({ kind: 'list' });
  const [detailTabState, setDetailTabState] = useState<{
    slug: string | null;
    tab: ProjectDetailTabKey;
  }>({ slug: null, tab: DEFAULT_PROJECT_DETAIL_TAB });

  const openProjectDetail = (slug: string) => {
    setDetailTabState((prev) => ({
      slug,
      tab: resolveDetailTabForProject(prev.slug, slug, prev.tab),
    }));
    setSubView({ kind: 'detail', slug });
  };

  const settingsBySlug = useMemo(() => {
    const map = new Map<string, ProjectDispatchSettings>();
    for (const s of projectDispatchSettings) {
      map.set(s.project_slug.toLowerCase(), s);
    }
    return map;
  }, [projectDispatchSettings]);

  const sortedProjects = useMemo(() => {
    return [...projects].sort((a, b) => {
      if (a.slug === activeProjectSlug) return -1;
      if (b.slug === activeProjectSlug) return 1;
      return a.name.localeCompare(b.name);
    });
  }, [projects, activeProjectSlug]);

  if (subView.kind === 'create') {
    return (
      <ProjectCreateForm
        onBack={() => setSubView({ kind: 'list' })}
        onCreated={(created) => openProjectDetail(created.slug)}
      />
    );
  }

  if (subView.kind === 'autopilots') {
    const selectedProject = projects.find(
      (p) => p.slug.toLowerCase() === subView.slug.toLowerCase(),
    );
    if (selectedProject) {
      return (
        <View style={{ gap: spacing.md }}>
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
              accessibilityLabel={`Back to ${selectedProject.name}`}
              onPress={() => setSubView({ kind: 'detail', slug: selectedProject.slug })}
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
              <Text style={[typography.headline, { color: colors.accent }]}>
                {selectedProject.name}
              </Text>
            </Pressable>
          </View>
          <AutopilotsView projectSlug={selectedProject.slug} embedded />
        </View>
      );
    }
  }

  if (subView.kind === 'model_routing') {
    const selectedProject = projects.find(
      (p) => p.slug.toLowerCase() === subView.slug.toLowerCase(),
    );
    if (selectedProject) {
      return (
        <ProjectModelRoutingView
          project={selectedProject}
          settings={settingsBySlug.get(selectedProject.slug.toLowerCase())}
          onBack={() => setSubView({ kind: 'detail', slug: selectedProject.slug })}
        />
      );
    }
  }

  if (subView.kind === 'skills') {
    const selectedProject = projects.find(
      (p) => p.slug.toLowerCase() === subView.slug.toLowerCase(),
    );
    if (selectedProject) {
      return (
        <ProjectSkillsView
          project={selectedProject}
          onBack={() => setSubView({ kind: 'detail', slug: selectedProject.slug })}
        />
      );
    }
  }

  if (subView.kind === 'memory') {
    const selectedProject = projects.find(
      (p) => p.slug.toLowerCase() === subView.slug.toLowerCase(),
    );
    if (selectedProject) {
      return (
        <ProjectMemoryView
          project={selectedProject}
          onBack={() => setSubView({ kind: 'detail', slug: selectedProject.slug })}
        />
      );
    }
  }

  if (subView.kind === 'members') {
    const selectedProject = projects.find(
      (p) => p.slug.toLowerCase() === subView.slug.toLowerCase(),
    );
    if (selectedProject) {
      return (
        <ProjectMembersView
          project={selectedProject}
          onBack={() => setSubView({ kind: 'detail', slug: selectedProject.slug })}
        />
      );
    }
  }

  if (subView.kind === 'detail') {
    const selectedProject = projects.find(
      (p) => p.slug.toLowerCase() === subView.slug.toLowerCase(),
    );
    if (selectedProject) {
      return (
        <ProjectDetailView
          project={selectedProject}
          settings={settingsBySlug.get(selectedProject.slug.toLowerCase())}
          activeTab={resolveDetailTabForProject(
            detailTabState.slug,
            selectedProject.slug,
            detailTabState.tab,
          )}
          onSelectTab={(tab) => setDetailTabState({ slug: selectedProject.slug, tab })}
          onBack={() => setSubView({ kind: 'list' })}
          onOpenAutopilots={() =>
            setSubView({ kind: 'autopilots', slug: selectedProject.slug })
          }
          onOpenModelRouting={() =>
            setSubView({ kind: 'model_routing', slug: selectedProject.slug })
          }
          onOpenSkills={() =>
            setSubView({ kind: 'skills', slug: selectedProject.slug })
          }
          onOpenMemory={() =>
            setSubView({ kind: 'memory', slug: selectedProject.slug })
          }
          onOpenDispatchConfig={onOpenDispatchConfig}
          onOpenMembers={() => setSubView({ kind: 'members', slug: selectedProject.slug })}
        />
      );
    }
  }

  return (
    <View style={{ gap: spacing.md }}>
      {/* Top Action Header */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: spacing.sm,
          flexWrap: 'wrap',
        }}
      >
        <Text style={[typography.subhead, { color: colors.textMuted, flex: 1, minWidth: 160 }]}>
          Select a project to configure permissions, autonomous mode, and integrations.
        </Text>

        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Create new project"
          onPress={() => setSubView({ kind: 'create' })}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 6,
            minHeight: 38,
            paddingHorizontal: spacing.md,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            backgroundColor: colors.accent,
            opacity: pressed ? 0.82 : 1,
          })}
        >
          <Icon name="plus" size={15} color={colors.onAccent} />
          <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
            New Project
          </Text>
        </Pressable>
      </View>

      {/* Projects List Submenu */}
      {sortedProjects.length > 0 ? (
        <SettingsGroup
          title={`All Projects (${sortedProjects.length})`}
          footer="Tap any project to open its permissions, GitHub repo sync, and metadata settings."
        >
          {sortedProjects.map((project, idx) => {
            const isActive = project.slug === activeProjectSlug;
            const settings = settingsBySlug.get(project.slug.toLowerCase());
            const hasLocal = settings?.local != null;
            const effectiveEnabled = hasLocal
              ? settings!.local!.enabled && (settings?.enabled ?? true)
              : settings?.local === null
                ? false
                : settings?.enabled ?? null;
            const effectiveAuto = hasLocal
              ? settings!.local!.allow_agent_worktree_edit &&
                (settings?.allow_agent_worktree_edit ?? true)
              : settings?.local === null
                ? false
                : settings?.allow_agent_worktree_edit ?? null;
            const badge = isActive
              ? { label: 'Active', tone: 'accent' as const }
              : effectiveAuto === true
                ? { label: 'Auto', tone: 'success' as const }
                : effectiveEnabled === false
                  ? { label: 'Paused', tone: 'muted' as const }
                  : undefined;

            return (
              <SettingsRow
                key={project.slug}
                isFirst={idx === 0}
                leading={<ProjectIcon slug={project.slug} name={project.name} size={34} />}
                title={project.name}
                subtitle={buildProjectSubtitle(project, settings)}
                badge={badge}
                showChevron
                onPress={() => openProjectDetail(project.slug)}
                accessibilityLabel={`Open settings for ${project.name}`}
              />
            );
          })}
        </SettingsGroup>
      ) : (
        <SettingsSectionCard>
          <View style={{ alignItems: 'center', gap: spacing.sm, paddingVertical: spacing.md }}>
            <Icon name="code-branch" size={24} color={colors.textMuted} />
            <Text style={[typography.headline, { color: colors.text }]}>No projects yet</Text>
            <Text style={[typography.subhead, { color: colors.textMuted, textAlign: 'center' }]}>
              Create your first Bridge project or provision a new GitHub repository right from here.
            </Text>
          </View>
        </SettingsSectionCard>
      )}
    </View>
  );
}
