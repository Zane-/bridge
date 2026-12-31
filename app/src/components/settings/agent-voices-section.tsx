import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Avatar } from '@/components/avatar';
import { BridgeLoader } from '@/components/bridge-loader';
import { voiceLabel, voiceSummary } from '@/lib/agent-voices';
import { canPlayVoiceSamples, playVoiceSample } from '@/lib/voice-sample';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { AgentVoiceRow, AgentVoices } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : 'Could not reach the hub';
}

/**
 * Settings → Voice Calls: the voice each agent speaks with. Shown to the hub owner. The list is
 * read again whenever `refreshOn` changes.
 */
export function AgentVoicesSection({ refreshOn }: { refreshOn: unknown }) {
  const { colors } = useAppTheme();
  const { api, showToast } = useBridgeStore();
  const [data, setData] = useState<AgentVoices | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [playing, setPlaying] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const load = useCallback(async () => {
    setError(null);
    try {
      setData(await api.getAgentVoices());
    } catch (err) {
      setError(errorText(err));
    }
  }, [api]);

  useEffect(() => {
    void load();
  }, [load, refreshOn]);

  const choose = async (agentId: string, voiceId: string | null) => {
    setSaving(true);
    try {
      setData(await api.chooseAgentVoice(agentId, voiceId));
    } catch (err) {
      showToast(errorText(err), 'danger');
    } finally {
      setSaving(false);
    }
  };

  const preview = async (agentId: string) => {
    setPlaying(agentId);
    try {
      await playVoiceSample(await api.previewAgentVoice(agentId));
    } catch (err) {
      showToast(errorText(err), 'danger');
    } finally {
      setPlaying(null);
    }
  };

  const button = (label: string, onPress: () => void, disabled = false, active = false) => (
    <Pressable
      accessibilityRole="button"
      accessibilityState={{ disabled, selected: active }}
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        minHeight: MIN_TOUCH_TARGET,
        justifyContent: 'center',
        paddingHorizontal: spacing.md,
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: active ? colors.accentBorder : colors.border,
        backgroundColor: active ? colors.accentSoft : colors.surface,
        opacity: disabled ? 0.5 : pressed ? 0.8 : 1,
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

  const agentRow = (voices: AgentVoices, row: AgentVoiceRow) => {
    const expanded = open === row.agent_id;
    return (
      <View
        key={row.agent_id}
        style={{
          gap: spacing.sm,
          paddingTop: spacing.sm,
          borderTopWidth: 1,
          borderTopColor: colors.borderSubtle,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
          <Avatar name={row.agent_id} agentId={row.agent_id} size={32} />
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
              {row.display_name || row.agent_id}
            </Text>
            <Text
              style={[
                typography.caption,
                { color: row.unavailable ? colors.warning : colors.textMuted },
              ]}
            >
              {voiceSummary(voices, row)}
            </Text>
          </View>
        </View>
        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
          {button(
            expanded ? 'Done' : 'Change',
            () => setOpen(expanded ? null : row.agent_id),
            voices.voices.length === 0,
          )}
          {canPlayVoiceSamples ? (
            playing === row.agent_id ? (
              <View style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center' }}>
                <BridgeLoader size="xs" tone="accent" accessibilityLabel="Making a sample" />
              </View>
            ) : (
              button(
                'Play sample',
                () => void preview(row.agent_id),
                playing !== null || !voices.worker_connected || !row.voice_id,
              )
            )
          ) : null}
        </View>
        {expanded ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            {button(
              'Automatic',
              () => void choose(row.agent_id, null),
              saving,
              row.source !== 'chosen' && !row.unavailable,
            )}
            {voices.voices.map((voiceId) => (
              <React.Fragment key={voiceId}>
                {button(
                  voiceLabel(voiceId),
                  () => void choose(row.agent_id, voiceId),
                  saving,
                  row.source === 'chosen' && row.voice_id === voiceId,
                )}
              </React.Fragment>
            ))}
          </View>
        ) : null}
      </View>
    );
  };

  return (
    <SettingsSectionCard>
      <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>Agent voices</Text>
      {data && !data.worker_connected ? (
        <Text style={[typography.caption, { color: colors.warning }]}>
          Start the voice worker to list its voices and play samples.
        </Text>
      ) : null}
      {!canPlayVoiceSamples ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Samples play in the web app.
        </Text>
      ) : null}
      {error ? (
        <View style={{ gap: spacing.xs, alignItems: 'flex-start' }}>
          <Text style={[typography.caption, { color: colors.danger }]}>{error}</Text>
          {button('Try again', () => void load())}
        </View>
      ) : null}
      {data && data.agents.length === 0 ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          No agents are registered yet.
        </Text>
      ) : null}
      {data ? data.agents.map((row) => agentRow(data, row)) : null}
    </SettingsSectionCard>
  );
}
