import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import {
  canManageProjectHooks,
  createHookOverridesDraft,
  formatEffectiveHookSettings,
  formatHookDurationMs,
  formatHookPhaseMeta,
  formatInjectedChars,
  isAbortError,
  isUnsupportedContextHooksError,
  normalizeProjectHookDescriptor,
  normalizeProjectHooksSettingsResponse,
  validateHookOverridesDraft,
  type HookOverridesDraft,
} from '@/lib/context-hooks';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { ProjectHookDescriptor, UpdateProjectHookSettingInput } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

function HookActionButton({
  label,
  primary,
  disabled,
  onPress,
}: {
  label: string;
  primary?: boolean;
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
        minHeight: 30,
        paddingHorizontal: spacing.sm + 2,
        paddingVertical: 5,
        borderRadius: radius.sm,
        borderWidth: 1,
        justifyContent: 'center',
        borderColor: primary ? colors.accent : colors.border,
        backgroundColor: primary ? colors.accent : colors.surfaceRaised,
        opacity: disabled ? 0.45 : pressed ? 0.78 : 1,
      })}
    >
      <Text
        style={[
          typography.caption,
          { color: primary ? colors.onAccent : colors.textSecondary, fontWeight: '700' },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );
}

/**
 * Per-project Context Hooks controls inside Project Settings → Automations.
 * Lists all registered context hooks, effective budgets/timeouts/priorities,
 * and Admin-only toggle + override controls (read-only for non-admin members).
 * Gracefully hides itself when connected to an older hub that returns 404.
 */
export function ProjectHooksCard({ projectSlug }: { projectSlug: string }) {
  const { colors } = useAppTheme();
  const { api, caller, showToast } = useBridgeStore();
  const canManage = canManageProjectHooks(caller);

  const [hooks, setHooks] = useState<ProjectHookDescriptor[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [unsupportedHub, setUnsupportedHub] = useState(false);
  const [savingHookIds, setSavingHookIds] = useState<Record<string, boolean>>({});
  const [editingHookId, setEditingHookId] = useState<string | null>(null);
  const [draft, setDraft] = useState<HookOverridesDraft>({
    priorityText: '',
    timeoutMsText: '',
    charBudgetText: '',
  });
  const [draftError, setDraftError] = useState<string | null>(null);

  const activeProjectSlugRef = useRef(projectSlug);
  activeProjectSlugRef.current = projectSlug;
  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  const loadHooks = useCallback(async () => {
    const requestSlug = projectSlug;
    if (activeProjectSlugRef.current !== requestSlug) return;

    abortRef.current?.abort();
    const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
    abortRef.current = controller;

    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    setLoading(true);
    setError(null);
    setUnsupportedHub(false);

    try {
      const raw = await api.listProjectHookSettings(requestSlug, {
        signal: controller?.signal,
      });
      if (reqSeqRef.current !== seq || activeProjectSlugRef.current !== requestSlug) return;
      const normalized = normalizeProjectHooksSettingsResponse(raw, requestSlug);
      setHooks(normalized.hooks);
    } catch (err) {
      if (
        reqSeqRef.current !== seq ||
        activeProjectSlugRef.current !== requestSlug ||
        isAbortError(err)
      ) {
        return;
      }
      if (isUnsupportedContextHooksError(err)) {
        setUnsupportedHub(true);
        setHooks([]);
      } else {
        setError(err instanceof Error ? err.message : 'Unable to load context hooks');
      }
    } finally {
      if (reqSeqRef.current === seq && activeProjectSlugRef.current === requestSlug) {
        setLoading(false);
      }
    }
  }, [api, projectSlug]);

  useEffect(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    reqSeqRef.current += 1;
    setHooks([]);
    setLoading(true);
    setError(null);
    setUnsupportedHub(false);
    setSavingHookIds({});
    setEditingHookId(null);
    setDraft({ priorityText: '', timeoutMsText: '', charBudgetText: '' });
    setDraftError(null);

    void loadHooks();

    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
      reqSeqRef.current += 1;
    };
  }, [loadHooks, projectSlug]);

  const applyHookPatch = useCallback(
    async (
      hook: ProjectHookDescriptor,
      patch: UpdateProjectHookSettingInput,
      successMessage?: string,
    ): Promise<boolean> => {
      if (!canManage) return false;
      const requestSlug = projectSlug;
      if (activeProjectSlugRef.current !== requestSlug) return false;

      if (Platform.OS !== 'web') {
        void Haptics.selectionAsync().catch(() => {});
      }

      setSavingHookIds((prev) => ({ ...prev, [hook.hook_id]: true }));
      try {
        const rawUpdated = await api.updateProjectHookSetting(requestSlug, hook.hook_id, patch);
        if (activeProjectSlugRef.current !== requestSlug) return false;
        const normalized = normalizeProjectHookDescriptor(rawUpdated, requestSlug);
        if (normalized) {
          setHooks((prev) => prev.map((h) => (h.hook_id === hook.hook_id ? normalized : h)));
        }
        if (successMessage) {
          showToast(successMessage, 'success');
        }
        return true;
      } catch (err) {
        if (activeProjectSlugRef.current === requestSlug) {
          showToast(
            err instanceof Error ? err.message : `Failed to update ${hook.display_name}`,
            'danger',
          );
        }
        return false;
      } finally {
        if (activeProjectSlugRef.current === requestSlug) {
          setSavingHookIds((prev) => {
            const next = { ...prev };
            delete next[hook.hook_id];
            return next;
          });
        }
      }
    },
    [api, canManage, projectSlug, showToast],
  );

  const openEditorForHook = (hook: ProjectHookDescriptor) => {
    if (!canManage) return;
    if (editingHookId === hook.hook_id) {
      setEditingHookId(null);
      setDraftError(null);
      return;
    }
    setEditingHookId(hook.hook_id);
    setDraft(createHookOverridesDraft(hook));
    setDraftError(null);
  };

  const handleSaveOverrides = async (hook: ProjectHookDescriptor) => {
    const validated = validateHookOverridesDraft(draft);
    if (!validated.ok) {
      setDraftError(validated.error);
      return;
    }
    setDraftError(null);
    const ok = await applyHookPatch(
      hook,
      validated.patch,
      `Saved overrides for ${hook.display_name}`,
    );
    if (ok) {
      setEditingHookId(null);
    }
  };

  const handleResetDefaults = async (hook: ProjectHookDescriptor) => {
    setDraftError(null);
    const ok = await applyHookPatch(
      hook,
      {
        priority_override: null,
        timeout_ms_override: null,
        char_budget_override: null,
      },
      `Reset ${hook.display_name} to defaults`,
    );
    if (ok) {
      setEditingHookId(null);
    }
  };

  const enabledCount = useMemo(
    () => hooks.filter((h) => h.setting?.enabled ?? true).length,
    [hooks],
  );

  // Older hubs without /api/projects/{slug}/hooks/settings hide this panel seamlessly.
  if (unsupportedHub) {
    return null;
  }

  const inputStyle = {
    minHeight: 36,
    paddingHorizontal: spacing.sm,
    paddingVertical: 6,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.surface,
    color: colors.text,
    fontSize: 12.5,
  };

  return (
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
          <Icon name="layers" size={16} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.text }]}>Context Hooks</Text>
        </View>
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
          {loading ? (
            <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Loading context hooks" />
          ) : hooks.length > 0 ? (
            <Badge
              label={`${enabledCount}/${hooks.length} enabled`}
              tone={enabledCount > 0 ? 'accent' : 'muted'}
            />
          ) : null}
          {!canManage ? <Badge label="Read-only" tone="muted" icon="lock" /> : null}
        </View>
      </View>

      <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
        Controls which lifecycle hooks assemble turn context and record run telemetry for this
        project.
        {!canManage ? ' Admin role required to modify hook settings.' : ''}
      </Text>

      {loading && hooks.length === 0 ? (
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
          <BridgeLoader size={12} tone="accent" accessibilityLabel="Loading registered hooks" />
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Loading registered context hooks…
          </Text>
        </View>
      ) : error ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.sm,
          }}
        >
          <Text style={[typography.caption, { color: colors.danger, flex: 1, minWidth: 0 }]}>
            {error}
          </Text>
          <HookActionButton label="Retry" onPress={() => void loadHooks()} />
        </View>
      ) : hooks.length === 0 ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          No context hooks are registered for this project yet.
        </Text>
      ) : (
        <View style={{ gap: spacing.md }}>
          {hooks.map((hook, idx) => {
            const effective = formatEffectiveHookSettings(hook);
            const isSaving = Boolean(savingHookIds[hook.hook_id]);
            const isEditing = canManage && editingHookId === hook.hook_id;

            return (
              <View
                key={hook.hook_id}
                style={{
                  borderTopWidth: idx === 0 ? 0 : 1,
                  borderTopColor: colors.borderSubtle,
                  paddingTop: idx === 0 ? 0 : spacing.md,
                  gap: spacing.xs + 2,
                }}
              >
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'flex-start',
                    justifyContent: 'space-between',
                    flexWrap: 'wrap',
                    gap: spacing.sm,
                  }}
                >
                  <View style={{ flex: 1, minWidth: 180, gap: 3 }}>
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        flexWrap: 'wrap',
                        gap: spacing.xs,
                      }}
                    >
                      <Text
                        numberOfLines={1}
                        style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}
                      >
                        {hook.display_name}
                      </Text>
                      <Badge label={hook.hook_id} tone="neutral" mono />
                      {effective.hasOverrides ? <Badge label="Custom" tone="accent" /> : null}
                    </View>
                    {hook.description ? (
                      <Text
                        style={[
                          typography.caption,
                          { color: colors.textMuted, lineHeight: 17 },
                        ]}
                      >
                        {hook.description}
                      </Text>
                    ) : null}
                  </View>

                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: spacing.xs,
                      flexShrink: 0,
                    }}
                  >
                    {isSaving ? (
                      <BridgeLoader
                        size="xs"
                        color={colors.accent}
                        accessibilityLabel={`Saving ${hook.display_name}`}
                      />
                    ) : null}
                    <BridgeSwitch
                      value={effective.enabled}
                      disabled={!canManage || isSaving}
                      onValueChange={(next) =>
                        void applyHookPatch(
                          hook,
                          { enabled: next },
                          `${hook.display_name} ${next ? 'enabled' : 'disabled'}`,
                        )
                      }
                      accessibilityLabel={`Toggle ${hook.display_name} context hook`}
                    />
                  </View>
                </View>

                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    flexWrap: 'wrap',
                    gap: 6,
                  }}
                >
                  {hook.phases.map((phase) => {
                    const phaseMeta = formatHookPhaseMeta(phase);
                    return (
                      <Badge
                        key={`${hook.hook_id}-${phase}`}
                        label={phaseMeta.shortLabel}
                        tone={phaseMeta.tone}
                      />
                    );
                  })}
                  <Text
                    style={[
                      typography.caption,
                      typography.tabular,
                      { color: colors.textSecondary, fontSize: 11.5 },
                    ]}
                  >
                    {`Priority ${effective.priority}${effective.priorityOverridden ? '*' : ''} · Timeout ${formatHookDurationMs(effective.timeoutMs)}${effective.timeoutOverridden ? '*' : ''} · Budget ${formatInjectedChars(effective.charBudget)}${effective.charBudgetOverridden ? '*' : ''}`}
                  </Text>
                </View>

                {canManage ? (
                  <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                    <HookActionButton
                      label={isEditing ? 'Close overrides' : 'Overrides'}
                      disabled={isSaving}
                      onPress={() => openEditorForHook(hook)}
                    />
                    {effective.hasOverrides && !isEditing ? (
                      <HookActionButton
                        label="Reset to default"
                        disabled={isSaving}
                        onPress={() => void handleResetDefaults(hook)}
                      />
                    ) : null}
                  </View>
                ) : null}

                {isEditing ? (
                  <View
                    style={{
                      padding: spacing.sm,
                      borderRadius: radius.sm,
                      backgroundColor: colors.canvas,
                      borderWidth: 1,
                      borderColor: colors.borderSubtle,
                      gap: spacing.sm,
                    }}
                  >
                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
                      <View style={{ flex: 1, minWidth: 100, gap: 4 }}>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {`Priority (def ${hook.default_priority})`}
                        </Text>
                        <BridgeTextInput
                          value={draft.priorityText}
                          onChangeText={(text) =>
                            setDraft((prev) => ({ ...prev, priorityText: text }))
                          }
                          placeholder={String(hook.default_priority)}
                          placeholderTextColor={colors.textMuted}
                          keyboardType="number-pad"
                          accessibilityLabel={`Priority override for ${hook.display_name}`}
                          style={[typography.mono, inputStyle]}
                        />
                      </View>
                      <View style={{ flex: 1, minWidth: 115, gap: 4 }}>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {`Timeout ms (def ${hook.default_timeout_ms})`}
                        </Text>
                        <BridgeTextInput
                          value={draft.timeoutMsText}
                          onChangeText={(text) =>
                            setDraft((prev) => ({ ...prev, timeoutMsText: text }))
                          }
                          placeholder={String(hook.default_timeout_ms)}
                          placeholderTextColor={colors.textMuted}
                          keyboardType="number-pad"
                          accessibilityLabel={`Timeout ms override for ${hook.display_name}`}
                          style={[typography.mono, inputStyle]}
                        />
                      </View>
                      <View style={{ flex: 1, minWidth: 115, gap: 4 }}>
                        <Text style={[typography.caption, { color: colors.textMuted }]}>
                          {`Char budget (def ${hook.default_char_budget})`}
                        </Text>
                        <BridgeTextInput
                          value={draft.charBudgetText}
                          onChangeText={(text) =>
                            setDraft((prev) => ({ ...prev, charBudgetText: text }))
                          }
                          placeholder={String(hook.default_char_budget)}
                          placeholderTextColor={colors.textMuted}
                          keyboardType="number-pad"
                          accessibilityLabel={`Char budget override for ${hook.display_name}`}
                          style={[typography.mono, inputStyle]}
                        />
                      </View>
                    </View>

                    <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
                      Leave any field blank to inherit the hub default.
                    </Text>

                    {draftError ? (
                      <Text
                        style={[
                          typography.caption,
                          { color: colors.danger, fontWeight: '600' },
                        ]}
                      >
                        {draftError}
                      </Text>
                    ) : null}

                    <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                      <HookActionButton
                        label="Save overrides"
                        primary
                        disabled={isSaving}
                        onPress={() => void handleSaveOverrides(hook)}
                      />
                      <HookActionButton
                        label="Reset to defaults"
                        disabled={
                          isSaving ||
                          (!effective.hasOverrides &&
                            !draft.priorityText.trim() &&
                            !draft.timeoutMsText.trim() &&
                            !draft.charBudgetText.trim())
                        }
                        onPress={() => void handleResetDefaults(hook)}
                      />
                      <HookActionButton
                        label="Cancel"
                        disabled={isSaving}
                        onPress={() => {
                          setEditingHookId(null);
                          setDraftError(null);
                        }}
                      />
                    </View>
                  </View>
                ) : null}
              </View>
            );
          })}
        </View>
      )}
    </SettingsSectionCard>
  );
}
