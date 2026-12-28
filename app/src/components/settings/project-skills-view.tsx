import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Platform,
  Pressable,
  Text,
  View,
} from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  Project,
  ProjectSkill,
  ProjectSkillsResponse,
  SkillMode,
} from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

const MAX_SKILL_NAME_CHARS = 80;
const MAX_SKILL_DESCRIPTION_CHARS = 240;
const MAX_SKILL_BODY_CHARS = 8_000;
const MAX_SKILLS_PER_PROJECT = 40;

const SKILL_MODES: { value: SkillMode; label: string }[] = [
  { value: 'build', label: 'Build' },
  { value: 'review', label: 'Review' },
  { value: 'plan', label: 'Plan' },
  { value: 'health_check', label: 'Health check' },
];

export function formatSkillModeLabel(mode: SkillMode): string {
  switch (mode) {
    case 'build':
      return 'Build';
    case 'review':
      return 'Review';
    case 'plan':
      return 'Plan';
    case 'health_check':
      return 'Health check';
  }
}

function ModePill({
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

interface SkillFormState {
  editingId: string | null;
  name: string;
  description: string;
  modes: SkillMode[];
  body: string;
  enabled: boolean;
}

const EMPTY_FORM: SkillFormState = {
  editingId: null,
  name: '',
  description: '',
  modes: [],
  body: '',
  enabled: true,
};

export function ProjectSkillsView({
  project,
  onBack,
}: {
  project: Project;
  onBack: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, copyText, showToast } = useBridgeStore();
  const isAdmin = caller?.role === 'admin';

  const [data, setData] = useState<ProjectSkillsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [warningsOpen, setWarningsOpen] = useState(false);

  const [formOpen, setFormOpen] = useState(false);
  const [form, setForm] = useState<SkillFormState>(EMPTY_FORM);
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});
  const loadSeqRef = useRef(0);

  const loadSkills = useCallback(async () => {
    const seq = loadSeqRef.current + 1;
    loadSeqRef.current = seq;
    setLoading(true);
    setLoadError(null);
    try {
      const res = await api.listProjectSkills(project.slug);
      if (loadSeqRef.current !== seq) return;
      setData(res);
    } catch (err) {
      if (loadSeqRef.current !== seq) return;
      setLoadError(err instanceof Error ? err.message : 'Failed to load project skills');
    } finally {
      if (loadSeqRef.current === seq) {
        setLoading(false);
      }
    }
  }, [api, project.slug]);

  useEffect(() => {
    setData(null);
    setFormOpen(false);
    setForm(EMPTY_FORM);
    setFormError(null);
    setConfirmDeleteId(null);
    setExpandedIds({});
    setWarningsOpen(false);
    void loadSkills();
  }, [loadSkills]);

  const adminSkills = useMemo(
    () => (data?.skills ?? []).filter((s) => s.source === 'admin'),
    [data],
  );
  const repoSkills = useMemo(
    () => (data?.skills ?? []).filter((s) => s.source === 'repo'),
    [data],
  );
  const adminNamesLower = useMemo(() => {
    const map = new Map<string, ProjectSkill>();
    for (const s of adminSkills) {
      map.set(s.name.trim().toLowerCase(), s);
    }
    return map;
  }, [adminSkills]);

  const triggerHaptic = () => {
    if (Platform.OS !== 'web') {
      void Haptics.selectionAsync().catch(() => {});
    }
  };

  const toggleExpanded = (id: string) => {
    setExpandedIds((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const openCreateForm = () => {
    if (!isAdmin) return;
    triggerHaptic();
    setForm(EMPTY_FORM);
    setFormError(null);
    setFormOpen(true);
  };

  const openEditForm = (skill: ProjectSkill) => {
    if (!isAdmin || skill.source !== 'admin') return;
    triggerHaptic();
    setConfirmDeleteId((prev) => (prev === skill.id ? null : prev));
    setForm({
      editingId: skill.id,
      name: skill.name,
      description: skill.description ?? '',
      modes: [...(skill.modes ?? [])],
      body: skill.body,
      enabled: skill.enabled,
    });
    setFormError(null);
    setFormOpen(true);
  };

  const toggleFormMode = (mode: SkillMode) => {
    setForm((prev) => {
      const exists = prev.modes.includes(mode);
      return {
        ...prev,
        modes: exists ? prev.modes.filter((m) => m !== mode) : [...prev.modes, mode],
      };
    });
  };

  const handleSubmitForm = async () => {
    if (!isAdmin || saving) return;
    const cleanName = form.name.trim();
    const cleanDescription = form.description.trim();
    const cleanBody = form.body.trim();

    if (!cleanName) {
      setFormError('Skill name is required.');
      return;
    }
    if (Array.from(cleanName).length > MAX_SKILL_NAME_CHARS) {
      setFormError(`Skill name must be at most ${MAX_SKILL_NAME_CHARS} characters.`);
      return;
    }
    if (Array.from(cleanDescription).length > MAX_SKILL_DESCRIPTION_CHARS) {
      setFormError(`Description must be at most ${MAX_SKILL_DESCRIPTION_CHARS} characters.`);
      return;
    }
    if (!cleanBody) {
      setFormError('Markdown playbook body is required.');
      return;
    }
    if (Array.from(cleanBody).length > MAX_SKILL_BODY_CHARS) {
      setFormError(`Playbook body must be at most ${MAX_SKILL_BODY_CHARS.toLocaleString()} characters.`);
      return;
    }

    const dup = adminSkills.find(
      (s) =>
        s.id !== form.editingId &&
        s.name.trim().toLowerCase() === cleanName.toLowerCase(),
    );
    if (dup) {
      setFormError(`An admin skill named "${dup.name}" already exists in this project.`);
      return;
    }

    setSaving(true);
    setFormError(null);
    try {
      if (form.editingId) {
        await api.updateProjectSkill(form.editingId, {
          name: cleanName,
          description: cleanDescription,
          modes: form.modes,
          body: cleanBody,
          enabled: form.enabled,
        });
        showToast(`Updated skill "${cleanName}"`, 'success');
      } else {
        await api.createProjectSkill(project.slug, {
          name: cleanName,
          description: cleanDescription,
          modes: form.modes,
          body: cleanBody,
          enabled: form.enabled,
        });
        showToast(`Added skill "${cleanName}"`, 'success');
      }
      setFormOpen(false);
      setForm(EMPTY_FORM);
      await loadSkills();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : 'Failed to save skill');
    } finally {
      setSaving(false);
    }
  };

  const handleToggleEnabled = async (skill: ProjectSkill) => {
    if (
      !isAdmin ||
      skill.source !== 'admin' ||
      togglingId ||
      (formOpen && form.editingId === skill.id)
    ) {
      return;
    }
    triggerHaptic();
    setTogglingId(skill.id);
    try {
      await api.updateProjectSkill(skill.id, { enabled: !skill.enabled });
      await loadSkills();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to update skill', 'danger');
    } finally {
      setTogglingId(null);
    }
  };

  const handleDelete = async (skill: ProjectSkill) => {
    if (
      !isAdmin ||
      skill.source !== 'admin' ||
      deletingId ||
      (formOpen && form.editingId === skill.id)
    ) {
      return;
    }
    triggerHaptic();
    setDeletingId(skill.id);
    try {
      await api.deleteProjectSkill(skill.id);
      setConfirmDeleteId(null);
      showToast(`Deleted skill "${skill.name}"`, 'success');
      await loadSkills();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete skill', 'danger');
    } finally {
      setDeletingId(null);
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

  const bodyCharCount = Array.from(form.body).length;
  const warnings = data?.warnings ?? [];

  const renderSkillCard = (skill: ProjectSkill) => {
    const isAdminSkill = skill.source === 'admin';
    const expanded = Boolean(expandedIds[skill.id]);
    const overriddenBy =
      !isAdminSkill ? adminNamesLower.get(skill.name.trim().toLowerCase()) ?? null : null;
    const confirmingDelete = confirmDeleteId === skill.id;
    const editingThisSkill = formOpen && form.editingId === skill.id;
    const busy = togglingId === skill.id || deletingId === skill.id;
    const actionsDisabled = busy || editingThisSkill;

    return (
      <SettingsSectionCard key={skill.id}>
        <View style={{ gap: spacing.xs }}>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <View style={{ flex: 1, minWidth: 160, gap: 4 }}>
              <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                <Text
                  selectable
                  style={[
                    typography.headline,
                    {
                      color: skill.enabled ? colors.text : colors.textMuted,
                      fontSize: 15,
                    },
                  ]}
                >
                  {skill.name}
                </Text>
                <Badge
                  label={isAdminSkill ? 'Admin' : 'Repo'}
                  tone={isAdminSkill ? 'accent' : 'neutral'}
                  icon={isAdminSkill ? 'shield' : 'code-branch'}
                />
                {!skill.enabled ? <Badge label="Disabled" tone="muted" /> : null}
                {editingThisSkill ? <Badge label="Editing" tone="accent" /> : null}
                {overriddenBy ? (
                  <Badge
                    label={
                      overriddenBy.enabled
                        ? 'Overridden by admin'
                        : 'Suppressed by admin'
                    }
                    tone="warning"
                  />
                ) : null}
              </View>
              {skill.description ? (
                <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                  {skill.description}
                </Text>
              ) : null}
              {skill.path ? (
                <Text selectable style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                  {skill.path}
                </Text>
              ) : null}
            </View>

            {isAdminSkill && isAdmin ? (
              <BridgeSwitch
                value={skill.enabled}
                disabled={actionsDisabled}
                onValueChange={() => void handleToggleEnabled(skill)}
              />
            ) : null}
          </View>

          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6, paddingTop: 2 }}>
            {skill.modes.length === 0 ? (
              <Badge label="All modes" tone="accent" />
            ) : (
              skill.modes.map((m) => (
                <Badge key={m} label={formatSkillModeLabel(m)} tone="neutral" />
              ))
            )}
            <Badge
              label={`${Array.from(skill.body).length.toLocaleString()} chars`}
              tone="muted"
            />
          </View>

          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.xs,
              paddingTop: spacing.xs,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <Pressable
              accessibilityRole="button"
              onPress={() => toggleExpanded(skill.id)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 32,
                paddingRight: spacing.sm,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon
                name={expanded ? 'chevron-up' : 'chevron-down'}
                size={14}
                color={colors.accent}
              />
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                {expanded ? 'Hide playbook' : 'View playbook'}
              </Text>
            </Pressable>

            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Copy ${skill.name} playbook`}
                onPress={() => void copyText(skill.body, `Copied ${skill.name}`)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 32,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="copy" size={12} color={colors.textSecondary} />
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  Copy
                </Text>
              </Pressable>

              {isAdminSkill && isAdmin ? (
                <>
                  <Pressable
                    accessibilityRole="button"
                    disabled={actionsDisabled}
                    onPress={() => openEditForm(skill)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      minHeight: 32,
                      paddingHorizontal: spacing.sm,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      backgroundColor: colors.accentSoft,
                      opacity: actionsDisabled ? 0.5 : pressed ? 0.75 : 1,
                    })}
                  >
                    <Icon name="edit" size={12} color={colors.accent} />
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                      {editingThisSkill ? 'Editing' : 'Edit'}
                    </Text>
                  </Pressable>

                  <Pressable
                    accessibilityRole="button"
                    disabled={actionsDisabled}
                    onPress={() =>
                      setConfirmDeleteId(confirmingDelete ? null : skill.id)
                    }
                    style={({ pressed }) => ({
                      minHeight: 32,
                      paddingHorizontal: spacing.sm,
                      borderRadius: radius.sm,
                      justifyContent: 'center',
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                      backgroundColor: colors.dangerSoft,
                      opacity: actionsDisabled ? 0.5 : pressed ? 0.75 : 1,
                    })}
                  >
                    <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                      {confirmingDelete ? 'Cancel' : 'Delete'}
                    </Text>
                  </Pressable>
                </>
              ) : null}
            </View>
          </View>

          {confirmingDelete && !editingThisSkill && isAdminSkill && isAdmin ? (
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.sm,
                padding: spacing.sm,
                borderRadius: radius.sm,
                backgroundColor: colors.dangerSoft,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.danger, flex: 1, minWidth: 160 }]}>
                {`Delete "${skill.name}"?${repoSkills.some((r) => r.name.trim().toLowerCase() === skill.name.trim().toLowerCase()) ? ' The default-branch repo skill with this name will apply again.' : ''}`}
              </Text>
              <Pressable
                accessibilityRole="button"
                disabled={busy}
                onPress={() => void handleDelete(skill)}
                style={({ pressed }) => ({
                  minHeight: 32,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  justifyContent: 'center',
                  backgroundColor: colors.danger,
                  opacity: busy ? 0.5 : pressed ? 0.8 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  {deletingId === skill.id ? 'Deleting…' : 'Confirm Delete'}
                </Text>
              </Pressable>
            </View>
          ) : null}

          {expanded ? (
            <View
              style={{
                padding: spacing.sm + 2,
                borderRadius: radius.sm,
                backgroundColor: colors.codeBg,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
              }}
            >
              <Text selectable style={[typography.mono, { color: colors.text, fontSize: 12, lineHeight: 18 }]}>
                {skill.body}
              </Text>
            </View>
          ) : null}
        </View>
      </SettingsSectionCard>
    );
  };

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

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Refresh skills"
            disabled={loading}
            onPress={() => void loadSkills()}
            style={({ pressed }) => ({
              minHeight: 36,
              paddingHorizontal: spacing.sm + 2,
              borderRadius: radius.sm,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 5,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.surface,
              opacity: loading ? 0.55 : pressed ? 0.78 : 1,
            })}
          >
            {loading ? (
              <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Refreshing skills" />
            ) : (
              <Icon name="refresh" size={14} color={colors.textSecondary} />
            )}
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              Refresh
            </Text>
          </Pressable>

          {isAdmin && !formOpen ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Add new skill"
              disabled={adminSkills.length >= MAX_SKILLS_PER_PROJECT}
              onPress={openCreateForm}
              style={({ pressed }) => ({
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                backgroundColor: colors.accent,
                opacity: adminSkills.length >= MAX_SKILLS_PER_PROJECT ? 0.45 : pressed ? 0.82 : 1,
              })}
            >
              <Icon name="plus" size={14} color={colors.onAccent} />
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                New Skill
              </Text>
            </Pressable>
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
            ? 'Trusted SKILL.md playbooks injected into matching turns (6,000-char prompt budget). Admin skills override or suppress default-branch repo skills of the same name; PR branches can never supply skills.'
            : 'Read-only view — sign in as an admin to add or edit skills. Trusted playbooks load from the default branch and admin settings.'}
        </Text>
        {data ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            <Badge label={`${adminSkills.length} admin`} tone={adminSkills.length > 0 ? 'accent' : 'muted'} icon="shield" />
            <Badge label={`${repoSkills.length} repo`} tone={repoSkills.length > 0 ? 'success' : 'muted'} icon="code-branch" />
            {data.repo_ref ? (
              <Badge
                label={
                  data.repo_commit_sha
                    ? `${data.repo_ref} · ${data.repo_commit_sha.slice(0, 7)}`
                    : data.repo_ref
                }
                tone="neutral"
              />
            ) : null}
          </View>
        ) : null}
      </SettingsSectionCard>

      {/* Non-fatal repo checkout error */}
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

      {/* Per-file repo loader warnings */}
      {warnings.length > 0 ? (
        <SettingsSectionCard>
          <Pressable
            accessibilityRole="button"
            onPress={() => setWarningsOpen((v) => !v)}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flex: 1 }}>
              <Icon name="alert" size={14} color={colors.warning} />
              <Text style={[typography.subhead, { color: colors.warning, fontWeight: '600' }]}>
                {`${warnings.length} repo skill ${warnings.length === 1 ? 'warning' : 'warnings'}`}
              </Text>
            </View>
            <Icon
              name={warningsOpen ? 'chevron-up' : 'chevron-down'}
              size={15}
              color={colors.warning}
            />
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

      {/* Admin Create / Edit Form */}
      {formOpen && isAdmin ? (
        <SettingsSectionCard>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.sm,
            }}
          >
            <Text style={[typography.headline, { color: colors.text }]}>
              {form.editingId ? 'Edit Skill' : 'New Admin Skill'}
            </Text>
            <Pressable
              accessibilityRole="button"
              disabled={saving}
              onPress={() => {
                setFormOpen(false);
                setForm(EMPTY_FORM);
                setFormError(null);
              }}
            >
              <Icon name="close" size={18} color={colors.textMuted} />
            </Pressable>
          </View>

          <View style={{ gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Name
            </Text>
            <BridgeTextInput
              value={form.name}
              onChangeText={(name) => setForm((prev) => ({ ...prev, name }))}
              placeholder="e.g. rust-conventions"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={!saving}
              style={[typography.mono, inputStyle]}
            />
          </View>

          <View style={{ gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Description (optional)
            </Text>
            <BridgeTextInput
              value={form.description}
              onChangeText={(description) => setForm((prev) => ({ ...prev, description }))}
              placeholder="When agents should follow this playbook"
              placeholderTextColor={colors.textMuted}
              editable={!saving}
              style={[typography.body, inputStyle]}
            />
          </View>

          <View style={{ gap: 6 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Turn Modes
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Select one or more modes, or leave on All modes to inject on every turn.
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              <ModePill
                label="All modes"
                selected={form.modes.length === 0}
                disabled={saving}
                onPress={() => setForm((prev) => ({ ...prev, modes: [] }))}
              />
              {SKILL_MODES.map((m) => (
                <ModePill
                  key={m.value}
                  label={m.label}
                  selected={form.modes.includes(m.value)}
                  disabled={saving}
                  onPress={() => toggleFormMode(m.value)}
                />
              ))}
            </View>
          </View>

          <View style={{ gap: 5 }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.sm,
              }}
            >
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                Playbook Body (Markdown)
              </Text>
              <Text
                style={[
                  typography.caption,
                  typography.tabular,
                  {
                    color:
                      bodyCharCount > MAX_SKILL_BODY_CHARS
                        ? colors.danger
                        : colors.textMuted,
                  },
                ]}
              >
                {`${bodyCharCount.toLocaleString()} / ${MAX_SKILL_BODY_CHARS.toLocaleString()}`}
              </Text>
            </View>
            <BridgeTextInput
              value={form.body}
              onChangeText={(body) => setForm((prev) => ({ ...prev, body }))}
              placeholder="Write clear instructions injected into [PROJECT SKILLS]…"
              placeholderTextColor={colors.textMuted}
              multiline
              editable={!saving}
              style={[
                typography.mono,
                inputStyle,
                { minHeight: 140, textAlignVertical: 'top', fontSize: 12.5 },
              ]}
            />
          </View>

          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.md,
            }}
          >
            <View style={{ flex: 1 }}>
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Enabled
              </Text>
              <Text style={[typography.caption, { color: colors.textMuted }]}>
                Disabled admin skills suppress matching repo skills of the same name.
              </Text>
            </View>
            <BridgeSwitch
              value={form.enabled}
              disabled={saving}
              onValueChange={(enabled) => setForm((prev) => ({ ...prev, enabled }))}
            />
          </View>

          {formError ? (
            <View
              style={{
                padding: spacing.sm,
                borderRadius: radius.sm,
                backgroundColor: colors.dangerSoft,
                borderWidth: 1,
                borderColor: colors.dangerBorder,
              }}
            >
              <Text style={[typography.caption, { color: colors.danger }]}>{formError}</Text>
            </View>
          ) : null}

          <View style={{ flexDirection: 'row', justifyContent: 'flex-end', gap: spacing.sm }}>
            <Pressable
              accessibilityRole="button"
              disabled={saving}
              onPress={() => {
                setFormOpen(false);
                setForm(EMPTY_FORM);
                setFormError(null);
              }}
              style={({ pressed }) => ({
                minHeight: 38,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                justifyContent: 'center',
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.canvas,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                Cancel
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={saving}
              onPress={() => void handleSubmitForm()}
              style={({ pressed }) => ({
                minHeight: 38,
                paddingHorizontal: spacing.lg,
                borderRadius: radius.sm,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                backgroundColor: colors.accent,
                opacity: saving ? 0.55 : pressed ? 0.82 : 1,
              })}
            >
              {saving ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving skill" />
              ) : (
                <Icon name="check" size={14} color={colors.onAccent} />
              )}
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                {form.editingId ? 'Save Skill' : 'Create Skill'}
              </Text>
            </Pressable>
          </View>
        </SettingsSectionCard>
      ) : null}

      {/* Loading / Error / Lists */}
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
          <Text style={[typography.subhead, { color: colors.danger, fontWeight: '600' }]}>
            {loadError}
          </Text>
          <Pressable
            accessibilityRole="button"
            onPress={() => void loadSkills()}
            style={{ alignSelf: 'flex-start', paddingVertical: 4 }}
          >
            <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
              Try again
            </Text>
          </Pressable>
        </View>
      ) : loading && !data ? (
        <View style={{ padding: spacing.xl, alignItems: 'center' }}>
          <BridgeLoader size="md" framed label="Loading project skills…" />
        </View>
      ) : (
        <View style={{ gap: spacing.md }}>
          {adminSkills.length > 0 ? (
            <View style={{ gap: spacing.xs }}>
              <Text
                style={[
                  typography.sectionTitle,
                  { color: colors.textMuted, paddingHorizontal: spacing.xs },
                ]}
              >
                {`Admin Skills (${adminSkills.length})`}
              </Text>
              {adminSkills.map(renderSkillCard)}
            </View>
          ) : null}

          {repoSkills.length > 0 ? (
            <View style={{ gap: spacing.xs }}>
              <Text
                style={[
                  typography.sectionTitle,
                  { color: colors.textMuted, paddingHorizontal: spacing.xs },
                ]}
              >
                {`Default-Branch Repo Skills (${repoSkills.length})`}
              </Text>
              {repoSkills.map(renderSkillCard)}
            </View>
          ) : null}

          {adminSkills.length === 0 && repoSkills.length === 0 ? (
            <SettingsSectionCard>
              <View style={{ alignItems: 'center', gap: spacing.xs, paddingVertical: spacing.md }}>
                <Icon name="sparkles" size={24} color={colors.textMuted} />
                <Text style={[typography.headline, { color: colors.text }]}>
                  No skills configured yet
                </Text>
                <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center', lineHeight: 17 }]}>
                  {`Add an admin skill above, or commit SKILL.md playbooks under .bridge/skills/ on ${data?.default_branch || project.default_branch || 'main'}.`}
                </Text>
              </View>
            </SettingsSectionCard>
          ) : null}
        </View>
      )}
    </View>
  );
}
