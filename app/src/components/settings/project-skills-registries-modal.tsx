import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { KeyboardAvoidingView, Modal, Platform, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { formatRelativeTime } from '@/lib/format';
import {
  createEmptyRegistryDraft,
  shortCommitSha,
  validateExternalSkillRegistryDraft,
  type ExternalSkillRegistryDraft,
} from '@/lib/skill-evals';
import { canManageSkills } from '@/lib/skill-triggers';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ExternalSkillRegistry } from '@/types/bridge';

import { SkillChoicePill } from './project-skills-primitives';

function isAbortError(err: unknown): boolean {
  return err instanceof Error && (err.name === 'AbortError' || /aborted/i.test(err.message));
}

/** Modal to inspect and manage pinned External Skill Registries (Hub-Global + Project-Scoped). */
export function SkillRegistriesModal({
  visible,
  projectSlug,
  projectName,
  onClose,
  onChanged,
}: {
  visible: boolean;
  projectSlug: string;
  projectName: string;
  onClose: () => void;
  onChanged?: () => void;
}) {
  const { colors } = useAppTheme();
  const { api, caller, showToast } = useBridgeStore();
  const isAdmin = canManageSkills(caller);

  const [registries, setRegistries] = useState<ExternalSkillRegistry[]>([]);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [formOpen, setFormOpen] = useState(false);
  const [draft, setDraft] = useState<ExternalSkillRegistryDraft>(() => createEmptyRegistryDraft('project'));
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);

  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const syncAbortRef = useRef<AbortController | null>(null);
  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;

  const stillOn = (slug: string) => activeProjectSlugRef.current === slug;

  const triggerHaptic = () => {
    if (Platform.OS !== 'web') void Haptics.selectionAsync().catch(() => {});
  };

  const cancelInFlight = useCallback(() => {
    reqSeqRef.current += 1;
    abortRef.current?.abort();
    abortRef.current = null;
    syncAbortRef.current?.abort();
    syncAbortRef.current = null;
    setLoading(false);
    setSyncingId(null);
  }, []);

  const loadRegistries = useCallback(async () => {
    const requestSlug = projectSlug;
    if (!requestSlug.trim()) return;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    const isCurrent = () =>
      reqSeqRef.current === seq && activeProjectSlugRef.current === requestSlug && !controller.signal.aborted;

    setLoading(true);
    setLoadError(null);
    try {
      const res = await api.listProjectSkillRegistries(requestSlug, { signal: controller.signal });
      if (!isCurrent()) return;
      setRegistries(Array.isArray(res?.registries) ? res.registries : []);
    } catch (err) {
      if (!isCurrent() || isAbortError(err)) return;
      setLoadError(err instanceof Error ? err.message : 'Failed to load external skill registries');
    } finally {
      if (reqSeqRef.current === seq) {
        if (abortRef.current === controller) abortRef.current = null;
        if (activeProjectSlugRef.current === requestSlug) setLoading(false);
      }
    }
  }, [api, projectSlug]);

  useEffect(() => {
    cancelInFlight();
    setRegistries([]);
    setLoadError(null);
    setFormOpen(false);
    setDraft(createEmptyRegistryDraft('project'));
    setFormError(null);
    setConfirmDeleteId(null);
    setTogglingId(null);
    setDeletingId(null);
  }, [projectSlug, cancelInFlight]);

  useEffect(() => {
    if (!visible) {
      cancelInFlight();
      return;
    }
    void loadRegistries();
  }, [visible, loadRegistries, cancelInFlight]);

  useEffect(
    () => () => {
      abortRef.current?.abort();
      syncAbortRef.current?.abort();
    },
    [],
  );

  const projectRegistries = useMemo(() => registries.filter((r) => !r.is_global), [registries]);
  const globalRegistries = useMemo(() => registries.filter((r) => r.is_global), [registries]);

  const handleCreate = async () => {
    if (!isAdmin || saving) return;
    const validated = validateExternalSkillRegistryDraft(draft);
    if (!validated.ok) {
      setFormError(validated.error);
      return;
    }
    triggerHaptic();
    const requestSlug = projectSlug;
    setSaving(true);
    setFormError(null);
    try {
      if (draft.scope === 'global') {
        await api.createGlobalSkillRegistry(validated.value);
      } else {
        await api.createProjectSkillRegistry(requestSlug, validated.value);
      }
      if (!stillOn(requestSlug)) return;
      showToast(
        `Added ${draft.scope === 'global' ? 'Hub-global' : 'project'} registry "${validated.value.name}"`,
        'success',
      );
      setFormOpen(false);
      setDraft(createEmptyRegistryDraft('project'));
      await loadRegistries();
      onChanged?.();
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      setFormError(err instanceof Error ? err.message : 'Failed to create registry');
    } finally {
      if (stillOn(requestSlug)) setSaving(false);
    }
  };

  const handleSync = async (reg: ExternalSkillRegistry) => {
    if (!isAdmin || syncingId) return;
    triggerHaptic();
    const requestSlug = projectSlug;
    syncAbortRef.current?.abort();
    const controller = new AbortController();
    syncAbortRef.current = controller;
    setSyncingId(reg.id);
    try {
      const res = await api.syncSkillRegistry(reg.id, { signal: controller.signal });
      if (!stillOn(requestSlug) || controller.signal.aborted) return;
      const warnings = Array.isArray(res.warnings) ? res.warnings : [];
      const warnSuffix = warnings.length > 0 ? ` · ${warnings.length} warnings` : '';
      showToast(
        `Synced "${reg.name}" @ ${shortCommitSha(res.pinned_commit_sha)}: ${res.skill_count} ${res.skill_count === 1 ? 'skill' : 'skills'}${res.cache_hit ? ' (cached)' : ''}${warnSuffix}`,
        warnings.length > 0 ? 'warning' : 'success',
      );
      await loadRegistries();
      onChanged?.();
    } catch (err) {
      if (!stillOn(requestSlug) || isAbortError(err)) return;
      showToast(err instanceof Error ? err.message : `Failed to sync "${reg.name}"`, 'danger');
      await loadRegistries();
    } finally {
      if (syncAbortRef.current === controller) syncAbortRef.current = null;
      if (stillOn(requestSlug)) setSyncingId(null);
    }
  };

  const handleToggleEnabled = async (reg: ExternalSkillRegistry) => {
    if (!isAdmin || togglingId) return;
    triggerHaptic();
    const requestSlug = projectSlug;
    setTogglingId(reg.id);
    try {
      await api.updateSkillRegistry(reg.id, { enabled: !reg.enabled });
      if (!stillOn(requestSlug)) return;
      await loadRegistries();
      onChanged?.();
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      showToast(err instanceof Error ? err.message : 'Failed to update registry', 'danger');
    } finally {
      if (stillOn(requestSlug)) setTogglingId(null);
    }
  };

  const handleDelete = async (reg: ExternalSkillRegistry) => {
    if (!isAdmin || deletingId) return;
    triggerHaptic();
    const requestSlug = projectSlug;
    setDeletingId(reg.id);
    try {
      await api.deleteSkillRegistry(reg.id);
      if (!stillOn(requestSlug)) return;
      setConfirmDeleteId(null);
      showToast(`Removed registry "${reg.name}"`, 'success');
      await loadRegistries();
      onChanged?.();
    } catch (err) {
      if (!stillOn(requestSlug)) return;
      showToast(err instanceof Error ? err.message : 'Failed to delete registry', 'danger');
    } finally {
      if (stillOn(requestSlug)) setDeletingId(null);
    }
  };

  const inputBase = {
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };

  const renderRegistryCard = (reg: ExternalSkillRegistry) => {
    const busy = syncingId === reg.id || togglingId === reg.id || deletingId === reg.id;
    const confirming = confirmDeleteId === reg.id;
    return (
      <View
        key={reg.id}
        style={{
          padding: spacing.md,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: reg.last_sync_error ? colors.warningBorder : colors.border,
          backgroundColor: colors.canvas,
          gap: spacing.xs + 2,
          opacity: reg.enabled ? 1 : 0.72,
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
          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6, flex: 1, minWidth: 160 }}>
            <Text selectable style={[typography.headline, { color: colors.text, fontSize: 15 }]}>
              {reg.name}
            </Text>
            <Badge
              label={reg.is_global ? 'Hub Global' : 'This Project'}
              tone={reg.is_global ? 'success' : 'accent'}
              icon={reg.is_global ? 'broadcast' : 'shield'}
            />
            <Badge label={shortCommitSha(reg.pinned_commit_sha)} tone="neutral" icon="code-branch" mono />
            <Badge
              label={`${reg.cached_skill_count} ${reg.cached_skill_count === 1 ? 'skill' : 'skills'}`}
              tone={reg.cached_skill_count > 0 ? 'neutral' : 'muted'}
              icon="layers"
            />
            {!reg.enabled ? <Badge label="Disabled" tone="muted" /> : null}
          </View>

          {isAdmin ? (
            <BridgeSwitch
              value={reg.enabled}
              disabled={busy}
              onValueChange={() => void handleToggleEnabled(reg)}
            />
          ) : null}
        </View>

        <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 11.5 }]}>
          {reg.repo_url}
        </Text>

        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6, alignItems: 'center' }}>
          {reg.subdir ? <Badge label={`subdir: ${reg.subdir}`} tone="muted" icon="file" mono /> : null}
          <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11.5 }]}>
            {reg.last_synced_at
              ? `Synced ${formatRelativeTime(reg.last_synced_at)}`
              : 'Not synced yet'}
          </Text>
        </View>

        {reg.last_sync_error ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'flex-start',
              gap: 6,
              padding: spacing.sm,
              borderRadius: radius.sm,
              backgroundColor: colors.warningSoft,
              borderWidth: 1,
              borderColor: colors.warningBorder,
            }}
          >
            <Icon name="alert" size={13} color={colors.warning} />
            <Text selectable style={[typography.caption, { color: colors.warning, flex: 1, lineHeight: 16 }]}>
              {reg.last_sync_error}
            </Text>
          </View>
        ) : null}

        {isAdmin ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'flex-end',
              flexWrap: 'wrap',
              gap: spacing.xs,
              paddingTop: spacing.xs,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
            }}
          >
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Sync ${reg.name} now`}
              disabled={busy || !reg.enabled}
              onPress={() => void handleSync(reg)}
              style={({ pressed }) => ({
                minHeight: 32,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 5,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                backgroundColor: colors.accentSoft,
                opacity: busy || !reg.enabled ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              {syncingId === reg.id ? (
                <BridgeLoader size="xs" color={colors.accent} accessibilityLabel={`Syncing ${reg.name}`} />
              ) : (
                <Icon name="refresh" size={12} color={colors.accent} />
              )}
              <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                {syncingId === reg.id ? 'Syncing…' : 'Sync Now'}
              </Text>
            </Pressable>

            <Pressable
              accessibilityRole="button"
              accessibilityLabel={confirming ? 'Cancel delete registry' : `Delete ${reg.name}`}
              disabled={busy}
              onPress={() => setConfirmDeleteId(confirming ? null : reg.id)}
              style={({ pressed }) => ({
                minHeight: 32,
                paddingHorizontal: spacing.sm + 2,
                borderRadius: radius.sm,
                justifyContent: 'center',
                borderWidth: 1,
                borderColor: colors.dangerBorder,
                backgroundColor: colors.dangerSoft,
                opacity: busy ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                {confirming ? 'Cancel' : 'Delete'}
              </Text>
            </Pressable>
          </View>
        ) : null}

        {confirming && isAdmin ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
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
              {reg.is_global
                ? `Remove Hub-global registry "${reg.name}" from all projects?`
                : `Remove registry "${reg.name}" from ${projectName}?`}
            </Text>
            <Pressable
              accessibilityRole="button"
              disabled={busy}
              onPress={() => void handleDelete(reg)}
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
                {deletingId === reg.id ? 'Removing…' : 'Confirm Delete'}
              </Text>
            </Pressable>
          </View>
        ) : null}
      </View>
    );
  };

  return (
    <Modal
      visible={visible}
      animationType="slide"
      presentationStyle={Platform.OS === 'ios' ? 'pageSheet' : 'overFullScreen'}
      transparent={Platform.OS !== 'ios'}
      allowSwipeDismissal={Platform.OS === 'ios'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{
          flex: 1,
          backgroundColor: Platform.OS === 'ios' ? colors.surface : colors.overlay,
          justifyContent: Platform.OS === 'ios' ? 'flex-start' : 'center',
          alignItems: Platform.OS === 'ios' ? 'stretch' : 'center',
          padding: Platform.OS === 'ios' ? 0 : spacing.md,
        }}
      >
        <View
          style={{
            flex: Platform.OS === 'ios' ? 1 : undefined,
            width: '100%',
            maxWidth: Platform.OS === 'ios' ? undefined : 680,
            maxHeight: Platform.OS === 'ios' ? undefined : '92%',
            backgroundColor: colors.surface,
            borderRadius: Platform.OS === 'ios' ? 0 : radius.lg,
            borderCurve: 'continuous',
            borderWidth: Platform.OS === 'ios' ? 0 : 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          <ModalHeader
            title="External Skill Registries"
            centerClearance={84}
            right={
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Close External Skill Registries"
                onPress={onClose}
                style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center', paddingLeft: spacing.sm }}
              >
                <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>Done</Text>
              </Pressable>
            }
          />

          <ScrollView contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }} keyboardShouldPersistTaps="handled">
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              Pin trusted external Git repositories by exact 40-character commit SHA. Registries sync declarative{' '}
              <Text style={typography.mono}>SKILL.md</Text> files read-only without symlinks or remote code execution.
            </Text>

            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                flexWrap: 'wrap',
                gap: spacing.xs,
              }}
            >
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Refresh registries"
                disabled={loading}
                onPress={() => void loadRegistries()}
                style={({ pressed }) => ({
                  minHeight: 34,
                  paddingHorizontal: spacing.sm + 2,
                  borderRadius: radius.sm,
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  borderWidth: 1,
                  borderColor: colors.border,
                  backgroundColor: colors.canvas,
                  opacity: loading ? 0.55 : pressed ? 0.8 : 1,
                })}
              >
                {loading ? (
                  <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Refreshing registries" />
                ) : (
                  <Icon name="refresh" size={13} color={colors.textSecondary} />
                )}
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  Refresh
                </Text>
              </Pressable>

              {isAdmin ? (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={formOpen ? 'Hide Add Registry form' : 'Add Registry'}
                  onPress={() => {
                    triggerHaptic();
                    setFormError(null);
                    setFormOpen((v) => !v);
                  }}
                  style={({ pressed }) => ({
                    minHeight: 34,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    backgroundColor: formOpen ? colors.canvas : colors.accent,
                    borderWidth: 1,
                    borderColor: formOpen ? colors.border : colors.accent,
                    opacity: pressed ? 0.82 : 1,
                  })}
                >
                  <Icon name={formOpen ? 'close' : 'plus'} size={13} color={formOpen ? colors.textSecondary : colors.onAccent} />
                  <Text
                    style={[
                      typography.caption,
                      { color: formOpen ? colors.textSecondary : colors.onAccent, fontWeight: '700' },
                    ]}
                  >
                    {formOpen ? 'Cancel' : 'Add Registry'}
                  </Text>
                </Pressable>
              ) : null}
            </View>

            {formOpen && isAdmin ? (
              <View
                style={{
                  padding: spacing.md,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  backgroundColor: colors.surfaceMuted,
                  gap: spacing.sm,
                }}
              >
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                  Add Pinned Skill Registry
                </Text>

                <View style={{ gap: 6 }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>SCOPE</Text>
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                    <SkillChoicePill
                      label={`This Project (${projectName})`}
                      selected={draft.scope === 'project'}
                      onPress={() => setDraft((prev) => ({ ...prev, scope: 'project' }))}
                    />
                    <SkillChoicePill
                      label="Hub Global"
                      selected={draft.scope === 'global'}
                      onPress={() => setDraft((prev) => ({ ...prev, scope: 'global' }))}
                    />
                  </View>
                </View>

                <View style={{ gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>NAME</Text>
                  <BridgeTextInput
                    value={draft.name}
                    onChangeText={(name) => setDraft((prev) => ({ ...prev, name }))}
                    placeholder="e.g. team-rust-playbooks"
                    placeholderTextColor={colors.textMuted}
                    autoCapitalize="none"
                    autoCorrect={false}
                    style={[typography.body, inputBase]}
                  />
                </View>

                <View style={{ gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    GIT REPOSITORY URL
                  </Text>
                  <BridgeTextInput
                    value={draft.repoUrl}
                    onChangeText={(repoUrl) => setDraft((prev) => ({ ...prev, repoUrl }))}
                    placeholder="https://github.com/org/skills-registry.git"
                    placeholderTextColor={colors.textMuted}
                    autoCapitalize="none"
                    autoCorrect={false}
                    style={[typography.mono, inputBase, { fontSize: 12.5 }]}
                  />
                </View>

                <View style={{ gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    PINNED COMMIT SHA (40 HEX CHARS)
                  </Text>
                  <BridgeTextInput
                    value={draft.pinnedCommitSha}
                    onChangeText={(pinnedCommitSha) => setDraft((prev) => ({ ...prev, pinnedCommitSha }))}
                    placeholder="a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
                    placeholderTextColor={colors.textMuted}
                    autoCapitalize="none"
                    autoCorrect={false}
                    style={[typography.mono, inputBase, { fontSize: 12.5 }]}
                  />
                </View>

                <View style={{ gap: 4 }}>
                  <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '700' }]}>
                    SUBDIRECTORY (OPTIONAL)
                  </Text>
                  <BridgeTextInput
                    value={draft.subdir}
                    onChangeText={(subdir) => setDraft((prev) => ({ ...prev, subdir }))}
                    placeholder="skills/rust"
                    placeholderTextColor={colors.textMuted}
                    autoCapitalize="none"
                    autoCorrect={false}
                    style={[typography.mono, inputBase, { fontSize: 12.5 }]}
                  />
                </View>

                <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                    Enabled immediately
                  </Text>
                  <BridgeSwitch
                    value={draft.enabled}
                    onValueChange={(enabled) => setDraft((prev) => ({ ...prev, enabled }))}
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

                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel="Save pinned skill registry"
                  disabled={saving}
                  onPress={() => void handleCreate()}
                  style={({ pressed }) => ({
                    minHeight: 40,
                    borderRadius: radius.sm,
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: 6,
                    backgroundColor: colors.accent,
                    opacity: saving ? 0.55 : pressed ? 0.82 : 1,
                  })}
                >
                  {saving ? (
                    <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving registry" />
                  ) : (
                    <Icon name="check" size={14} color={colors.onAccent} />
                  )}
                  <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                    {saving ? 'Adding Registry…' : 'Add Pinned Registry'}
                  </Text>
                </Pressable>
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
                }}
              >
                <Text style={[typography.caption, { color: colors.danger }]}>{loadError}</Text>
              </View>
            ) : null}

            {loading && registries.length === 0 ? (
              <View style={{ paddingVertical: spacing.xl, alignItems: 'center' }}>
                <BridgeLoader size="md" framed label="Loading skill registries…" />
              </View>
            ) : registries.length === 0 ? (
              <View
                style={{
                  alignItems: 'center',
                  gap: spacing.xs,
                  padding: spacing.lg,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.borderSubtle,
                  backgroundColor: colors.surfaceMuted,
                }}
              >
                <Icon name="layers" size={22} color={colors.textMuted} />
                <Text style={[typography.headline, { color: colors.text }]}>No external registries configured</Text>
                <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center', lineHeight: 17 }]}>
                  {isAdmin
                    ? 'Add a pinned Git repository above to share curated SKILL.md packs for this project or across the Hub.'
                    : 'No external skill registries are configured for this project yet.'}
                </Text>
              </View>
            ) : (
              <View style={{ gap: spacing.md }}>
                {projectRegistries.length > 0 ? (
                  <View style={{ gap: spacing.xs }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      {`PROJECT REGISTRIES (${projectRegistries.length})`}
                    </Text>
                    {projectRegistries.map(renderRegistryCard)}
                  </View>
                ) : null}

                {globalRegistries.length > 0 ? (
                  <View style={{ gap: spacing.xs }}>
                    <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                      {`HUB-GLOBAL REGISTRIES (${globalRegistries.length})`}
                    </Text>
                    {globalRegistries.map(renderRegistryCard)}
                  </View>
                ) : null}
              </View>
            )}
          </ScrollView>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
