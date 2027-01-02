import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  AgentHarnessInfo,
  CallActions,
  DispatchModelCatalogResponse,
  ModelSelection,
  VoiceSettings,
  VoiceSettingsPatch,
} from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

const ACTIONS: { value: CallActions; label: string; detail: string }[] = [
  {
    value: 'per_call',
    label: 'Choose in each call',
    detail: 'Agents only read until you turn on Agents can act in a call.',
  },
  {
    value: 'always',
    label: 'Always on',
    detail:
      'Agents you name or call on can post and file tasks in every call. A call a teammate has joined stays read-only.',
  },
  { value: 'never', label: 'Always off', detail: 'Agents only read, in every call.' },
];

/** Matches the hub's limit. */
const MAX_INSTRUCTIONS = 4000;

/** Only these runtimes can join a call. */
const CALL_RUNTIMES = ['claude', 'agy'];

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : 'Could not reach the hub';
}

/**
 * Settings → Voice Calls: whether agents may act, what they are told as they join, and the model
 * each one takes calls on. Shown to the hub owner.
 */
export function CallSettingsSection({ refreshOn }: { refreshOn: unknown }) {
  const { colors } = useAppTheme();
  const { api, showToast } = useBridgeStore();
  const [settings, setSettings] = useState<VoiceSettings | null>(null);
  const [catalog, setCatalog] = useState<DispatchModelCatalogResponse | null>(null);
  const [draft, setDraft] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const load = useCallback(async () => {
    setError(null);
    try {
      const [next, models] = await Promise.all([api.getVoiceSettings(), api.getDispatchModels()]);
      setSettings(next);
      setCatalog(models);
    } catch (err) {
      setError(errorText(err));
    }
  }, [api]);

  useEffect(() => {
    void load();
  }, [load, refreshOn]);

  const save = async (patch: VoiceSettingsPatch) => {
    setSaving(true);
    try {
      setSettings(await api.updateVoiceSettings(patch));
      return true;
    } catch (err) {
      showToast(errorText(err), 'danger');
      return false;
    } finally {
      setSaving(false);
    }
  };

  const chip = (label: string, onPress: () => void, active = false, disabled = false) => (
    <Pressable
      key={label}
      accessibilityRole="button"
      accessibilityState={{ disabled: disabled || saving, selected: active }}
      disabled={disabled || saving}
      onPress={onPress}
      style={({ pressed }) => ({
        minHeight: MIN_TOUCH_TARGET,
        justifyContent: 'center',
        paddingHorizontal: spacing.md,
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: active ? colors.accentBorder : colors.border,
        backgroundColor: active ? colors.accentSoft : colors.surface,
        opacity: disabled || saving ? 0.6 : pressed ? 0.8 : 1,
      })}
    >
      <Text
        style={[
          typography.caption,
          { color: active ? colors.accent : colors.text, fontWeight: '600' },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );

  const heading = (title: string, detail: string) => (
    <View style={{ gap: 2 }}>
      <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>{title}</Text>
      <Text style={[typography.caption, { color: colors.textMuted }]}>{detail}</Text>
    </View>
  );

  if (!settings || !catalog) {
    return error ? (
      <SettingsSectionCard>
        <Text style={[typography.caption, { color: colors.danger }]}>{error}</Text>
        {chip('Try again', () => void load())}
      </SettingsSectionCard>
    ) : null;
  }

  const agents = catalog.agents.filter((agent) => CALL_RUNTIMES.includes(agent.runtime));
  const text = draft ?? settings.instructions;

  const agentRow = (agent: AgentHarnessInfo) => {
    const handle = agent.agent_id.toLowerCase();
    const chosen: ModelSelection | undefined = settings.models[handle];
    const models = catalog.harnesses.find((h) => h.runtime === agent.runtime)?.models ?? [];
    const option = models.find((m) => m.id === chosen?.model);
    const expanded = open === handle;
    const set = (selection: ModelSelection | null) =>
      void save({ models: { [handle]: selection } });
    return (
      <View
        key={agent.agent_id}
        style={{
          gap: spacing.sm,
          paddingTop: spacing.sm,
          borderTopWidth: 1,
          borderTopColor: colors.borderSubtle,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
          <Avatar name={agent.agent_id} agentId={agent.agent_id} size={32} />
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
              {agent.display_name || agent.agent_id}
            </Text>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              {chosen
                ? [option?.label ?? chosen.model, chosen.effort].filter(Boolean).join(' · ')
                : `Usual model (${agent.default_model || 'CLI default'})`}
            </Text>
          </View>
          {chip(expanded ? 'Done' : 'Change', () => setOpen(expanded ? null : handle))}
        </View>
        {expanded ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {chip('Usual model', () => set(null), !chosen)}
            {models.map((model) =>
              chip(model.label, () => set({ model: model.id }), chosen?.model === model.id),
            )}
          </View>
        ) : null}
        {/* Antigravity's call session takes no effort: it is part of the model's name. */}
        {expanded && chosen && agent.runtime === 'claude' && option?.supports_effort ? (
          <View style={{ gap: spacing.xs }}>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Effort (lower answers sooner)
            </Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
              {chip('Default', () => set({ model: chosen.model }), !chosen.effort)}
              {option.effort_levels.map((effort) =>
                chip(
                  effort,
                  () => set({ model: chosen.model, effort }),
                  chosen.effort === effort,
                ),
              )}
            </View>
          </View>
        ) : null}
      </View>
    );
  };

  return (
    <View style={{ gap: spacing.lg }}>
      <SettingsSectionCard>
        {heading('Agents can act', 'Merging, deploying and approving stay closed either way.')}
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
          {ACTIONS.map(({ value, label }) =>
            chip(
              label,
              () => void save({ agent_actions: value }),
              settings.agent_actions === value,
            ),
          )}
        </View>
        <Text style={[typography.caption, { color: colors.textSecondary }]}>
          {ACTIONS.find((a) => a.value === settings.agent_actions)?.detail}
        </Text>
      </SettingsSectionCard>

      <SettingsSectionCard>
        {heading(
          'Call models',
          'A faster model answers sooner. A change applies the next time an agent is invited.',
        )}
        {agents.length === 0 ? (
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            No agents in the dispatch config can join calls.
          </Text>
        ) : (
          agents.map(agentRow)
        )}
      </SettingsSectionCard>

      <SettingsSectionCard>
        {heading(
          'Call briefing',
          'Each agent is told the project goal, active milestones, open and recently merged work, waiting approvals and the last call summary as it joins. Add anything else here.',
        )}
        <BridgeTextInput
          accessibilityLabel="Instructions for agents in calls"
          multiline
          maxLength={MAX_INSTRUCTIONS}
          value={text}
          onChangeText={setDraft}
          placeholder="For example: lead with what is blocked, and keep answers under three sentences."
          placeholderTextColor={colors.textMuted}
          style={[
            typography.body,
            {
              minHeight: 96,
              textAlignVertical: 'top',
              color: colors.text,
              padding: spacing.md,
              borderRadius: radius.md,
              borderWidth: 1,
              borderColor: colors.border,
              backgroundColor: colors.canvas,
            },
          ]}
        />
        <View style={{ flexDirection: 'row', justifyContent: 'flex-end' }}>
          {chip(
            'Save instructions',
            () =>
              void save({ instructions: text }).then((saved) => {
                if (saved) setDraft(null);
              }),
            false,
            text === settings.instructions,
          )}
        </View>
      </SettingsSectionCard>
    </View>
  );
}
