import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { AGENT_PROMPT_CHANNEL, buildSkillAgentPrompt } from '@/lib/agent-prompt-creators';
import {
  canCreateGlobalSkill,
  canDeleteSkill,
  canEditSkillContent,
  canManageSkills,
  canToggleProjectSkillOverride,
  countSkillsByActivation,
  countSkillsBySource,
  createEmptySkillDraft,
  filterSkills,
  formatSkillActivationMeta,
  formatSkillSourceMeta,
  formatSkillTurnModeLabel,
  normalizeProjectSkills,
  SKILL_ACTIVATION_MODES,
  SKILL_LIMITS,
  SKILL_SOURCES,
  skillDraftFromSkill,
  validateSkillDraft,
  type SkillDraft,
  type SkillFilterState,
} from '@/lib/skill-triggers';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Project, ProjectSkill, ProjectSkillsResponse, SkillMode, SkillSource } from '@/types/bridge';

import { ProjectSkillCard } from './project-skills-card';
import { ProjectSkillEditor, type SkillAgentRequest } from './project-skills-editor';
import { SkillEvalModal } from './project-skills-eval-modal';
import { SkillActionButton, SkillChoicePill } from './project-skills-primitives';
import { SkillRegistriesModal } from './project-skills-registries-modal';
import { SkillTriggerTestModal } from './project-skills-trigger-tester';
import { SettingsSectionCard } from './settings-primitives';

export function formatSkillModeLabel(mode: SkillMode): string {
  return formatSkillTurnModeLabel(mode);
}

const DEFAULT_FILTER: SkillFilterState = { source: 'all', activation: 'all' };

const SECTION_ORDER: SkillSource[] = ['admin', 'repo', 'hub_global', 'external_registry'];

function sectionTitle(source: SkillSource, count: number): string {
  switch (source) {
    case 'admin':
      return `Project Skills (${count})`;
    case 'repo':
      return `Default-Branch Repo Skills (${count})`;
    case 'external_registry':
      return `External Registry Skills (${count})`;
    case 'hub_global':
      return `Hub-Global Defaults (${count})`;
  }
}

function isAbortError(err: unknown): boolean {
  return err instanceof Error && (err.name === 'AbortError' || /aborted/i.test(err.message));
}

export function ProjectSkillsView({ project, onBack }: { project: Project; onBack: () => void }) {
  const { colors } = useAppTheme();
  const { api, caller, copyText, showToast } = useBridgeStore();
  const isAdmin = canManageSkills(caller);

  const [data, setData] = useState<ProjectSkillsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [warningsOpen, setWarningsOpen] = useState(false);
  const [filter, setFilter] = useState<SkillFilterState>(DEFAULT_FILTER);

  const [formOpen, setFormOpen] = useState(false);
  const [draft, setDraft] = useState<SkillDraft>(() => createEmptySkillDraft());
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [overridingId, setOverridingId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});
  const [testerOpen, setTesterOpen] = useState(false);
  const [evalModalOpen, setEvalModalOpen] = useState(false);
  const [evalTargetSkill, setEvalTargetSkill] = useState<ProjectSkill | null>(null);
  const [registriesOpen, setRegistriesOpen] = useState(false);
  const [reindexing, setReindexing] = useState(false);

  const loadSeqRef = useRef(0);
  const loadAbortRef = useRef<AbortController | null>(null);
  const activeProjectSlugRef = useRef(project.slug);
  activeProjectSlugRef.current = project.slug;

  const loadSkills = useCallback(async () => {
    const requestSlug = project.slug;
    const seq = loadSeqRef.current + 1;
    loadSeqRef.current = seq;
    loadAbortRef.current?.abort();
    const controller = new AbortController();
    loadAbortRef.current = controller;
    const isCurrent = () =>
      loadSeqRef.current === seq && activeProjectSlugRef.current === requestSlug && !controller.signal.aborted;
    setLoading(true);
    setLoadError(null);
    try {
      const res = await api.listProjectSkills(requestSlug, { signal: controller.signal });
      if (!isCurrent()) return;
      setData({ ...res, skills: normalizeProjectSkills(res.skills) });
    } catch (err) {
      if (!isCurrent() || isAbortError(err)) return;
      setLoadError(err instanceof Error ? err.message : 'Failed to load project skills');
    } finally {
      if (loadSeqRef.current === seq) {
        if (loadAbortRef.current === controller) loadAbortRef.current = null;
        if (activeProjectSlugRef.current === requestSlug) setLoading(false);
      }
    }
  }, [api, project.slug]);

  useEffect(() => {
    setData(null);
    setFormOpen(false);
    setDraft(createEmptySkillDraft());
    setFormError(null);
    setConfirmDeleteId(null);
    setExpandedIds({});
    setWarningsOpen(false);
    setFilter(DEFAULT_FILTER);
    setTesterOpen(false);
    setEvalModalOpen(false);
    setEvalTargetSkill(null);
    setRegistriesOpen(false);
    setReindexing(false);
    void loadSkills();
  }, [loadSkills]);

  useEffect(() => () => loadAbortRef.current?.abort(), []);

  const skills = useMemo(() => data?.skills ?? [], [data]);
  const sourceCounts = useMemo(() => countSkillsBySource(skills), [skills]);
  const activationCounts = useMemo(() => countSkillsByActivation(skills), [skills]);
  const filtered = useMemo(() => filterSkills(skills, filter), [skills, filter]);
  const adminSkills = useMemo(() => skills.filter((s) => s.source === 'admin'), [skills]);

  const triggerHaptic = () => {
    if (Platform.OS !== 'web') void Haptics.selectionAsync().catch(() => {});
  };

  /** True when a mutation started for `slug` may still touch state (the user did not switch projects). */
  const stillOn = (slug: string) => activeProjectSlugRef.current === slug;

  const closeForm = () => {
    setFormOpen(false);
    setDraft(createEmptySkillDraft());
    setFormError(null);
  };

  const openCreateForm = () => {
    if (!isAdmin) return;
    triggerHaptic();
    setDraft(createEmptySkillDraft());
    setFormError(null);
    setFormOpen(true);
  };

  const openEditForm = (skill: ProjectSkill) => {
    if (!canEditSkillContent(skill, caller)) return;
    triggerHaptic();
    setConfirmDeleteId((prev) => (prev === skill.id ? null : prev));
    setDraft(skillDraftFromSkill(skill));
    setFormError(null);
    setFormOpen(true);
  };

  const handleSubmitForm = async () => {
    if (!isAdmin || saving) return;
    const validated = validateSkillDraft(draft, skills);
    if (!validated.ok) {
      setFormError(validated.error);
      return;
    }
    const creatingGlobal = !draft.editingId && draft.scope === 'hub_global';
    if (creatingGlobal && !canCreateGlobalSkill(caller)) {
      setFormError('Only admins can create Hub-global skills.');
      return;
    }
    if (!draft.editingId && !creatingGlobal && adminSkills.length >= SKILL_LIMITS.skillsPerProject) {
      setFormError(`This project already has the maximum of ${SKILL_LIMITS.skillsPerProject} project skills.`);
      return;
    }
    const requestSlug = project.slug;
    const payload = validated.value;
    setSaving(true);
    setFormError(null);
    try {
      if (draft.editingId) {
        await api.updateProjectSkill(draft.editingId, payload);
        if (!stillOn(requestSlug)) return;
        showToast(`Updated skill "${payload.name}"`, 'success');
      } else if (creatingGlobal) {
        await api.createGlobalSkill(payload);
        if (!stillOn(requestSlug)) return;
        showToast(`Added Hub-global skill "${payload.name}"`, 'success');
      } else {
        await api.createProjectSkill(requestSlug, payload);
        if (!stillOn(requestSlug)) return;
        showToast(`Added skill "${payload.name}"`, 'success');
      }
      closeForm();
      await loadSkills();
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      setFormError(err instanceof Error ? err.message : 'Failed to save skill');
    } finally {
      if (stillOn(requestSlug)) setSaving(false);
    }
  };

  const handleAskAgent = async ({ agent, userPrompt, scope, editingSkill }: SkillAgentRequest) => {
    const requestSlug = project.slug.trim();
    if (!isAdmin) throw new Error('Only admins can create skills.');
    if (!requestSlug) throw new Error('Select a project first.');
    if (!editingSkill && scope === 'hub_global' && !canCreateGlobalSkill(caller)) {
      throw new Error('Only admins can create Hub-global skills.');
    }
    const body = buildSkillAgentPrompt({
      agentId: agent.agent_id,
      projectSlug: requestSlug,
      projectName: project.name,
      scope,
      userPrompt,
      editingSkill,
    });
    await api.postMessage({
      project_slug: requestSlug,
      channel: AGENT_PROMPT_CHANNEL,
      body,
      mentions: [agent.agent_id],
    });
    if (!stillOn(requestSlug)) return;
    const verb = editingSkill ? 'update' : 'create';
    showToast(`Asked @${agent.agent_id} in #${AGENT_PROMPT_CHANNEL} to ${verb} the skill`, 'success');
    closeForm();
  };

  const handleToggleEnabled = async (skill: ProjectSkill) => {
    if (!canEditSkillContent(skill, caller) || togglingId || (formOpen && draft.editingId === skill.id)) return;
    triggerHaptic();
    const requestSlug = project.slug;
    setTogglingId(skill.id);
    try {
      await api.updateProjectSkill(skill.id, { enabled: !skill.enabled });
      if (!stillOn(requestSlug)) return;
      await loadSkills();
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      showToast(err instanceof Error ? err.message : 'Failed to update skill', 'danger');
    } finally {
      if (stillOn(requestSlug)) setTogglingId(null);
    }
  };

  const handleToggleOverride = async (skill: ProjectSkill) => {
    if (!canToggleProjectSkillOverride(skill, caller) || !skill.enabled || overridingId) return;
    triggerHaptic();
    const requestSlug = project.slug;
    const enabled = skill.overridden_disabled === true;
    setOverridingId(skill.id);
    setData((prev) =>
      prev
        ? {
            ...prev,
            skills: prev.skills.map((s) => (s.id === skill.id ? { ...s, overridden_disabled: !enabled } : s)),
          }
        : prev,
    );
    try {
      await api.overrideProjectSkill(requestSlug, skill.id, { enabled });
      if (!stillOn(requestSlug)) return;
      showToast(
        enabled ? `Re-enabled "${skill.name}" for ${project.name}` : `Disabled "${skill.name}" for ${project.name}`,
        'success',
      );
      await loadSkills();
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      showToast(err instanceof Error ? err.message : 'Failed to update project override', 'danger');
      await loadSkills();
    } finally {
      if (stillOn(requestSlug)) setOverridingId(null);
    }
  };

  const handleDelete = async (skill: ProjectSkill) => {
    if (!canDeleteSkill(skill, caller) || deletingId || (formOpen && draft.editingId === skill.id)) return;
    triggerHaptic();
    const requestSlug = project.slug;
    setDeletingId(skill.id);
    try {
      await api.deleteProjectSkill(skill.id);
      if (!stillOn(requestSlug)) return;
      setConfirmDeleteId(null);
      showToast(`Deleted skill "${skill.name}"`, 'success');
      await loadSkills();
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      showToast(err instanceof Error ? err.message : 'Failed to delete skill', 'danger');
    } finally {
      if (stillOn(requestSlug)) setDeletingId(null);
    }
  };

  const handleReindex = async () => {
    if (!isAdmin || reindexing) return;
    triggerHaptic();
    const requestSlug = project.slug;
    setReindexing(true);
    try {
      const res = await api.reindexProjectSkills(requestSlug);
      if (!stillOn(requestSlug)) return;
      showToast(
        `Skill index (${res.mode}): ${res.embedded} embedded · ${res.skipped} skipped${res.failed > 0 ? ` · ${res.failed} failed` : ''}`,
        res.failed > 0 ? 'warning' : 'success',
      );
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      showToast(err instanceof Error ? err.message : 'Failed to re-index skills', 'danger');
    } finally {
      if (stillOn(requestSlug)) setReindexing(false);
    }
  };

  const warnings = data?.warnings ?? [];
  const filterActive = filter.source !== 'all' || filter.activation !== 'all';

  const renderCard = (skill: ProjectSkill) => (
    <ProjectSkillCard
      key={skill.id}
      skill={skill}
      allSkills={skills}
      caller={caller}
      expanded={Boolean(expandedIds[skill.id])}
      editing={formOpen && draft.editingId === skill.id}
      confirmingDelete={confirmDeleteId === skill.id}
      toggling={togglingId === skill.id}
      overriding={overridingId === skill.id}
      deleting={deletingId === skill.id}
      onToggleExpanded={() => setExpandedIds((prev) => ({ ...prev, [skill.id]: !prev[skill.id] }))}
      onCopy={() => void copyText(skill.body, `Copied ${skill.name}`)}
      onEval={() => {
        triggerHaptic();
        setEvalTargetSkill(skill);
        setEvalModalOpen(true);
      }}
      onEdit={() => openEditForm(skill)}
      onToggleEnabled={() => void handleToggleEnabled(skill)}
      onToggleOverride={() => void handleToggleOverride(skill)}
      onRequestDelete={() => setConfirmDeleteId((prev) => (prev === skill.id ? null : skill.id))}
      onConfirmDelete={() => void handleDelete(skill)}
    />
  );

  return (
    <View style={{ gap: spacing.md }}>
      {/* Submenu Header */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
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

        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs }}>
          <SkillActionButton
            label="Refresh"
            icon="refresh"
            accessibilityLabel="Refresh skills"
            disabled={loading}
            onPress={() => void loadSkills()}
            loading={
              loading ? <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Refreshing skills" /> : undefined
            }
          />
          <SkillActionButton
            label="Test Triggers"
            icon="now"
            tone="accent"
            accessibilityLabel="Open skill trigger tester"
            onPress={() => {
              triggerHaptic();
              setTesterOpen(true);
            }}
          />
          <SkillActionButton
            label="Run Evals"
            icon="check-circle"
            accessibilityLabel="Run deterministic skill evals"
            onPress={() => {
              triggerHaptic();
              setEvalTargetSkill(null);
              setEvalModalOpen(true);
            }}
          />
          <SkillActionButton
            label="Registries"
            icon="layers"
            accessibilityLabel="Manage external skill registries"
            onPress={() => {
              triggerHaptic();
              setRegistriesOpen(true);
            }}
          />
          {isAdmin ? (
            <SkillActionButton
              label={reindexing ? 'Re-indexing…' : 'Re-index'}
              icon="layers"
              accessibilityLabel="Re-index skill embeddings"
              disabled={reindexing}
              onPress={() => void handleReindex()}
              loading={
                reindexing ? (
                  <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Re-indexing skills" />
                ) : undefined
              }
            />
          ) : null}
          {isAdmin && !formOpen ? (
            <SkillActionButton
              label="New Skill"
              icon="plus"
              tone="primary"
              accessibilityLabel="Add new skill"
              onPress={openCreateForm}
            />
          ) : null}
        </View>
      </View>

      {/* Trusted Sources Info Strip */}
      <SettingsSectionCard>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <Icon name="sparkles" size={16} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.text }]}>Project Skills</Text>
        </View>
        <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
          {isAdmin
            ? 'Trusted SKILL.md playbooks merged from pinned external registries, Hub-global defaults, default-branch repo skills, and project skills. Always skills inject on matching modes; Triggered skills fire only on a path, keyword, error, or high-precision semantic match. Precedence: project > repo > Hub global > external registry, and any inherited skill can be disabled for this project.'
            : 'Read-only view — sign in as an admin to add, edit, or override skills. Trusted playbooks load from pinned external registries, Hub defaults, the default branch, and admin settings (precedence: project > repo > Hub global > external registry).'}
        </Text>
        {data ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            <Badge label={`${sourceCounts.admin} project`} tone={sourceCounts.admin > 0 ? 'accent' : 'muted'} icon="shield" />
            <Badge label={`${sourceCounts.repo} repo`} tone={sourceCounts.repo > 0 ? 'neutral' : 'muted'} icon="code-branch" />
            <Badge
              label={`${sourceCounts.hub_global} hub global`}
              tone={sourceCounts.hub_global > 0 ? 'success' : 'muted'}
              icon="broadcast"
            />
            <Badge
              label={`${sourceCounts.external_registry} registry`}
              tone={sourceCounts.external_registry > 0 ? 'neutral' : 'muted'}
              icon="layers"
            />
            <Badge
              label={`${activationCounts.triggered} triggered`}
              tone={activationCounts.triggered > 0 ? 'warning' : 'muted'}
              icon="now"
            />
            {data.repo_ref ? (
              <Badge
                label={data.repo_commit_sha ? `${data.repo_ref} · ${data.repo_commit_sha.slice(0, 7)}` : data.repo_ref}
                tone="neutral"
              />
            ) : null}
          </View>
        ) : null}
      </SettingsSectionCard>

      {data?.repo_error ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'flex-start',
            gap: spacing.xs,
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.warningSoft,
            borderWidth: 1,
            borderColor: colors.warningBorder,
          }}
        >
          <Icon name="alert" size={15} color={colors.warning} />
          <Text style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 17 }]}>
            {`Default-branch repo skills unavailable: ${data.repo_error}`}
          </Text>
        </View>
      ) : null}

      {warnings.length > 0 ? (
        <SettingsSectionCard>
          <Pressable
            accessibilityRole="button"
            onPress={() => setWarningsOpen((v) => !v)}
            style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
              <Icon name="alert" size={14} color={colors.warning} />
              <Text style={[typography.subhead, { color: colors.warning, fontWeight: '600' }]}>
                {`${warnings.length} repo skill ${warnings.length === 1 ? 'warning' : 'warnings'}`}
              </Text>
            </View>
            <Icon name={warningsOpen ? 'chevron-up' : 'chevron-down'} size={15} color={colors.warning} />
          </Pressable>
          {warningsOpen ? (
            <View style={{ gap: 4 }}>
              {warnings.map((w, idx) => (
                <Text
                  key={`${idx}-${w}`}
                  selectable
                  style={[typography.mono, { color: colors.textSecondary, fontSize: 11.5, lineHeight: 16 }]}
                >
                  {`• ${w}`}
                </Text>
              ))}
            </View>
          ) : null}
        </SettingsSectionCard>
      ) : null}

      {formOpen && isAdmin ? (
        <ProjectSkillEditor
          key={`${project.slug}:${draft.editingId ?? 'new'}`}
          draft={draft}
          setDraft={setDraft}
          saving={saving}
          error={formError}
          canCreateGlobal={canCreateGlobalSkill(caller)}
          projectSlug={project.slug}
          projectName={project.name}
          onCancel={closeForm}
          onSubmit={() => void handleSubmitForm()}
          onAskAgent={handleAskAgent}
        />
      ) : null}

      {skills.length > 0 ? (
        <View style={{ gap: spacing.xs }}>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            <SkillChoicePill
              label="All sources"
              selected={filter.source === 'all'}
              count={skills.length}
              onPress={() => setFilter((prev) => ({ ...prev, source: 'all' }))}
            />
            {SKILL_SOURCES.map((source) => (
              <SkillChoicePill
                key={source}
                label={formatSkillSourceMeta(source).label}
                selected={filter.source === source}
                count={sourceCounts[source]}
                onPress={() => setFilter((prev) => ({ ...prev, source: prev.source === source ? 'all' : source }))}
              />
            ))}
          </View>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            <SkillChoicePill
              label="Any activation"
              selected={filter.activation === 'all'}
              onPress={() => setFilter((prev) => ({ ...prev, activation: 'all' }))}
            />
            {SKILL_ACTIVATION_MODES.map((mode) => (
              <SkillChoicePill
                key={mode}
                label={formatSkillActivationMeta(mode).label}
                selected={filter.activation === mode}
                count={activationCounts[mode]}
                onPress={() =>
                  setFilter((prev) => ({ ...prev, activation: prev.activation === mode ? 'all' : mode }))
                }
              />
            ))}
          </View>
        </View>
      ) : null}

      {loadError ? (
        <View
          style={{
            padding: spacing.md,
            borderRadius: radius.md,
            backgroundColor: colors.dangerSoft,
            borderWidth: 1,
            borderColor: colors.dangerBorder,
            gap: spacing.xs,
          }}
        >
          <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600' }]}>{loadError}</Text>
          <Pressable
            accessibilityRole="button"
            onPress={() => void loadSkills()}
            style={{ alignSelf: 'flex-start', paddingVertical: 4 }}
          >
            <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>Try again</Text>
          </Pressable>
        </View>
      ) : loading && !data ? (
        <View style={{ padding: spacing.xl, alignItems: 'center' }}>
          <BridgeLoader size="md" framed label="Loading project skills…" />
        </View>
      ) : (
        <View style={{ gap: spacing.md }}>
          {SECTION_ORDER.map((source) => {
            const list = filtered.filter((s) => s.source === source);
            if (list.length === 0) return null;
            return (
              <View key={source} style={{ gap: spacing.xs }}>
                <Text style={[typography.sectionTitle, { color: colors.textMuted, paddingHorizontal: spacing.xs }]}>
                  {sectionTitle(source, list.length)}
                </Text>
                {list.map(renderCard)}
              </View>
            );
          })}

          {skills.length > 0 && filtered.length === 0 && filterActive ? (
            <SettingsSectionCard>
              <View style={{ alignItems: 'center', gap: spacing.xs, paddingVertical: spacing.sm }}>
                <Icon name="filter" size={20} color={colors.textMuted} />
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  No skills match these filters
                </Text>
                <Pressable accessibilityRole="button" onPress={() => setFilter(DEFAULT_FILTER)}>
                  <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>Clear filters</Text>
                </Pressable>
              </View>
            </SettingsSectionCard>
          ) : null}

          {skills.length === 0 ? (
            <SettingsSectionCard>
              <View style={{ alignItems: 'center', gap: spacing.xs, paddingVertical: spacing.md }}>
                <Icon name="sparkles" size={24} color={colors.textMuted} />
                <Text style={[typography.headline, { color: colors.text }]}>No skills configured yet</Text>
                <Text
                  style={[typography.caption, { color: colors.textMuted, textAlign: 'center', lineHeight: 17 }]}
                >
                  {`Add a project or Hub-global skill above, or commit SKILL.md playbooks under .bridge/skills/ on ${data?.default_branch || project.default_branch || 'main'}.`}
                </Text>
              </View>
            </SettingsSectionCard>
          ) : null}
        </View>
      )}

      <SkillTriggerTestModal visible={testerOpen} projectSlug={project.slug} onClose={() => setTesterOpen(false)} />
      <SkillEvalModal
        visible={evalModalOpen}
        projectSlug={project.slug}
        targetSkill={evalTargetSkill}
        onClose={() => {
          setEvalModalOpen(false);
          setEvalTargetSkill(null);
        }}
      />
      <SkillRegistriesModal
        visible={registriesOpen}
        projectSlug={project.slug}
        projectName={project.name}
        onClose={() => setRegistriesOpen(false)}
        onChanged={() => void loadSkills()}
      />
    </View>
  );
}
