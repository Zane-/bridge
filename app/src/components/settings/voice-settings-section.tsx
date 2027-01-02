import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ApiError } from '@/lib/api';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { VoiceCheck, VoiceCheckReport, VoiceSetupStatus } from '@/types/bridge';

import { AgentVoicesSection } from './agent-voices-section';
import { CallSettingsSection } from './call-settings-section';
import { SettingsGroup, SettingsRow, SettingsSectionCard } from './settings-primitives';

const CONFIG_SNIPPET = `[voice]
enabled = true
livekit_url = "wss://<hub>.<tailnet>.ts.net:7880"
livekit_api_url = "http://127.0.0.1:7880"`;

const ENGINE_TEXT = {
  local: { value: 'Local', detail: 'No vendor key needed' },
  stand_ins: { value: 'Stand-ins', detail: 'No real speech: started with --fake-vendors' },
  unknown: { value: 'Unknown', detail: 'Update and restart the voice worker' },
};

function errorText(err: unknown): string {
  if (err instanceof ApiError && err.status === 404) {
    return 'This hub is older than the app. Update and restart it to set up voice calls.';
  }
  return err instanceof Error ? err.message : 'Could not reach the hub';
}

export function VoiceSettingsSection() {
  const { colors } = useAppTheme();
  const { api, caller, copyText } = useBridgeStore();
  const isOwner = caller?.role === 'admin';

  const [status, setStatus] = useState<VoiceSetupStatus | null>(null);
  const [report, setReport] = useState<VoiceCheckReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const next = await api.getVoiceSetup();
      setStatus(next);
      setReport(next.enabled ? await api.checkVoiceSetup() : null);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }, [api]);

  useEffect(() => {
    if (isOwner) void load();
  }, [isOwner, load]);

  const privacyGroup = (
    <SettingsGroup
      title="Privacy & Data"
      footer="Echo cancellation and noise suppression turn on by default when call audio is available."
    >
      <SettingsRow
        isFirst
        icon="shield"
        iconTone="success"
        title="Audio storage"
        subtitle="Bridge does not record or store raw call audio."
        subtitleNumberOfLines={null}
        value="Not stored"
      />
      <SettingsRow
        icon="broadcast"
        iconTone="accent"
        title="Live transcription"
        subtitle="Microphone audio streams to LiveKit and speech-to-text for captions. Only masked text goes to the transcript, call router, and text-to-speech."
        subtitleNumberOfLines={null}
        value="Masked text"
      />
      <SettingsRow
        icon="lock"
        iconTone="neutral"
        title="Agent permissions"
        subtitle="Call agents use single-project bcall_ credentials and only read unless actions are on, for one call or for all of them. Speaking never approves tasks, merges, or deploys."
        subtitleNumberOfLines={null}
        value="Read-only by default"
      />
    </SettingsGroup>
  );

  if (!isOwner) {
    return (
      <View style={{ gap: spacing.lg }}>
        {privacyGroup}
        <SettingsSectionCard>
          <Text style={[typography.body, { color: colors.textSecondary }]}>
            Only the hub owner can configure LiveKit and voice worker settings.
          </Text>
        </SettingsSectionCard>
      </View>
    );
  }

  const summary = !status
    ? null
    : status.enabled
      ? { title: 'Calls are on', detail: status.livekit_url ?? '', tone: 'success' as const }
      : status.requested
        ? {
            title: 'Calls are not working',
            detail: status.problem ?? 'Restart the hub to apply its voice settings.',
            tone: 'danger' as const,
          }
        : {
            title: 'Calls are off',
            detail: 'This is the default. Set up LiveKit on the hub machine to turn them on.',
            tone: 'neutral' as const,
          };

  const checkRow = (title: string, check: VoiceCheck, isFirst = false) => (
    <SettingsRow
      isFirst={isFirst}
      icon={check.ok ? 'check-circle' : 'x-circle'}
      iconTone={check.ok ? 'success' : 'danger'}
      title={title}
      // The explanation of a failure is too long for the row's two lines.
      subtitle={check.ok ? check.detail : undefined}
      value={check.ok ? 'Works' : 'Failed'}
    />
  );
  // A worker says nothing until something fails, so this is not proof that speech works.
  const serviceRow = (title: string, health: 'ok' | 'down') => (
    <SettingsRow
      icon={health === 'ok' ? 'check-circle' : 'x-circle'}
      iconTone={health === 'ok' ? 'neutral' : 'danger'}
      title={title}
      value={health === 'ok' ? 'No problem reported' : 'Down'}
    />
  );
  const failures = report ? [report.server, report.address].filter((check) => !check.ok) : [];

  return (
    <View style={{ gap: spacing.lg }}>
      {summary ? (
        <SettingsGroup>
          <SettingsRow isFirst icon="broadcast" iconTone={summary.tone} title={summary.title} />
          {summary.detail ? (
            <Text
              selectable
              style={[
                typography.caption,
                { color: colors.textSecondary, paddingHorizontal: spacing.lg, paddingBottom: spacing.md },
              ]}
            >
              {summary.detail}
            </Text>
          ) : null}
        </SettingsGroup>
      ) : null}

      {error ? <Text style={[typography.caption, { color: colors.danger }]}>{error}</Text> : null}

      {report ? (
        <View style={{ gap: spacing.xs }}>
          <SettingsGroup
            title="LiveKit"
            footer="Both are tried from the hub machine. They do not show that audio gets through from a phone or another computer."
          >
            {checkRow('Key and secret', report.server, true)}
            {checkRow('Address for devices', report.address)}
          </SettingsGroup>
          {failures.map((check) => (
            <Text
              key={check.detail}
              selectable
              style={[typography.caption, { color: colors.danger, paddingHorizontal: spacing.xs }]}
            >
              {check.detail}
            </Text>
          ))}
        </View>
      ) : null}

      {status?.requested ? (
        <SettingsGroup
          title="Hub Secrets"
          footer="The hub reads these from its environment. Their values are never sent to the app."
        >
          {status.secrets.map((secret, index) => (
            <SettingsRow
              key={secret.env}
              isFirst={index === 0}
              icon="lock"
              iconTone={secret.set ? 'success' : 'danger'}
              title={secret.label}
              subtitle={secret.env}
              value={secret.set ? 'Set' : 'Missing'}
            />
          ))}
        </SettingsGroup>
      ) : null}

      {status?.enabled ? (
        <SettingsGroup
          title="Speech"
          footer="Problems show here only during a call. The voice worker's output says what went wrong."
        >
          <SettingsRow
            isFirst
            icon="hub"
            iconTone={status.worker_connected ? 'success' : 'warning'}
            title="Voice worker"
            subtitle={status.worker_connected ? undefined : 'Needed for captions and agent voices'}
            value={status.worker_connected ? 'Connected' : 'Not running'}
          />
          {status.speech ? (
            <>
              <SettingsRow
                icon={status.speech.engine === 'local' ? 'check-circle' : 'alert'}
                iconTone={status.speech.engine === 'local' ? 'success' : 'warning'}
                title="Speech engines"
                subtitle={ENGINE_TEXT[status.speech.engine ?? 'unknown'].detail}
                value={ENGINE_TEXT[status.speech.engine ?? 'unknown'].value}
              />
              {serviceRow('Speech to text', status.speech.stt)}
              {serviceRow('Text to speech', status.speech.tts)}
            </>
          ) : null}
        </SettingsGroup>
      ) : null}

      {status?.enabled ? <CallSettingsSection refreshOn={status} /> : null}

      {status?.enabled ? <AgentVoicesSection refreshOn={status} /> : null}

      {privacyGroup}

      {status && !status.enabled ? (
        <SettingsSectionCard>
          <Text style={[typography.caption, { color: colors.textSecondary }]}>
            Add this to the hub&apos;s config file, set the three secrets where the hub starts, then
            restart it. docs/voice-setup.md has every step.
          </Text>
          <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 11 }]}>
            {CONFIG_SNIPPET}
          </Text>
          <Pressable
            accessibilityRole="button"
            onPress={() => void copyText(CONFIG_SNIPPET, 'Copied voice config')}
            style={{ minHeight: MIN_TOUCH_TARGET, justifyContent: 'center', alignSelf: 'flex-start' }}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>Copy</Text>
          </Pressable>
        </SettingsSectionCard>
      ) : null}

      <Pressable
        accessibilityRole="button"
        disabled={busy}
        onPress={() => void load()}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'center',
          gap: spacing.xs,
          minHeight: MIN_TOUCH_TARGET,
          borderRadius: radius.md,
          borderWidth: 1,
          borderColor: colors.border,
          backgroundColor: colors.surface,
          opacity: busy ? 0.6 : pressed ? 0.8 : 1,
        })}
      >
        {busy ? (
          <BridgeLoader size="xs" tone="accent" accessibilityLabel="Checking" />
        ) : (
          <Icon name="refresh" size={14} color={colors.textSecondary} />
        )}
        <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
          Check again
        </Text>
      </Pressable>
    </View>
  );
}
