import React, { useCallback, useEffect, useState } from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { formatRelativeTime } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { TaskSyncConfig, TaskSyncReport, TaskSyncStatus } from '@/types/bridge';

import { SettingsSectionCard } from './settings-primitives';
import { parseCommandArgv } from './verify-suites-editor';

/** How often the status is re-read: quickly during a sync, slowly otherwise. */
const RUNNING_POLL_MS = 2000;
const IDLE_POLL_MS = 30000;
/** IDs listed before the rest is only counted. */
const MAX_LISTED = 12;

function listed(ids: string[]): string {
  const rest = ids.length - MAX_LISTED;
  const shown = ids.slice(0, MAX_LISTED).join(', ');
  return rest > 0 ? `${shown} and ${rest} more` : shown;
}

function counts(report: TaskSyncReport): string {
  const parts = [
    `${report.created} created`,
    `${report.updated} updated`,
    `${report.unchanged} unchanged`,
  ];
  if (report.not_created > 0) parts.push(`${report.not_created} not imported`);
  const milestones = report.milestones_created + report.milestones_updated;
  if (milestones > 0) parts.push(`${milestones} milestones changed`);
  return parts.join(' · ');
}

/** Quotes the arguments that would otherwise be split again. */
function formatArgv(argv: string[]): string {
  return argv
    .map((arg) => (/[\s"']/.test(arg) ? (arg.includes('"') ? `'${arg}'` : `"${arg}"`) : arg))
    .join(' ');
}

function ActionButton({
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
        paddingHorizontal: spacing.md,
        paddingVertical: 7,
        borderRadius: radius.sm,
        borderWidth: 1,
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

/** Admin-only: the project's task file export command and how its sync stands. */
export function TaskSyncCard({
  projectSlug,
  config,
  saving,
  onSave,
}: {
  projectSlug: string;
  config: TaskSyncConfig | null;
  saving: boolean;
  onSave: (next: TaskSyncConfig | null) => Promise<boolean>;
}) {
  const { colors } = useAppTheme();
  const { api, showToast } = useBridgeStore();
  const savedCommand = config ? formatArgv(config.command) : '';
  const savedTimeout = config?.timeout_secs ? String(config.timeout_secs) : '';
  const [command, setCommand] = useState(savedCommand);
  const [timeout, setTimeoutText] = useState(savedTimeout);
  const [status, setStatus] = useState<TaskSyncStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  useEffect(() => {
    setCommand(savedCommand);
    setTimeoutText(savedTimeout);
    setFormError(null);
  }, [projectSlug, savedCommand, savedTimeout]);

  useEffect(() => {
    setStatus(null);
  }, [projectSlug]);

  const refresh = useCallback(async () => {
    try {
      setStatus(await api.getTaskSync(projectSlug));
    } catch {
      // The next poll tries again.
    }
  }, [api, projectSlug]);

  const running = status?.running ?? false;
  useEffect(() => {
    void refresh();
    const timer = setInterval(() => void refresh(), running ? RUNNING_POLL_MS : IDLE_POLL_MS);
    return () => clearInterval(timer);
  }, [refresh, running, savedCommand]);

  const act = async (request: () => Promise<TaskSyncStatus>, failure: string) => {
    setBusy(true);
    try {
      setStatus(await request());
    } catch (err) {
      showToast(err instanceof Error ? err.message : failure, 'danger');
    } finally {
      setBusy(false);
    }
  };

  const handleSave = async () => {
    const argv = parseCommandArgv(command.trim());
    if (argv.length === 0) {
      setFormError('Enter a program and its arguments.');
      return;
    }
    const seconds = timeout.trim() ? Number(timeout.trim()) : null;
    if (seconds !== null && (!Number.isInteger(seconds) || seconds < 1 || seconds > 3600)) {
      setFormError('Timeout must be a whole number from 1 to 3600 seconds.');
      return;
    }
    setFormError(null);
    // Environment variables set through the API are kept.
    await onSave({ command: argv, timeout_secs: seconds, env: config?.env ?? {} });
  };

  const state = status?.state ?? null;
  const report = state?.report ?? null;
  const dirty = command.trim() !== savedCommand || timeout.trim() !== savedTimeout;
  const inputStyle = {
    minHeight: 38,
    paddingHorizontal: spacing.sm + 2,
    paddingVertical: 7,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };
  const muted = [typography.caption, { color: colors.textMuted, lineHeight: 17 }];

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
          <Icon name="refresh" size={16} color={colors.accent} />
          <Text style={[typography.headline, { color: colors.text }]}>Task File Sync</Text>
        </View>
        {saving || running ? (
          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Syncing tasks" />
        ) : !config ? (
          <Badge label="Off" tone="muted" />
        ) : state?.last_error ? (
          <Badge label="Failed" tone="danger" icon="alert" />
        ) : state?.synced_at ? (
          <Badge label="Synced" tone="success" icon="check" />
        ) : (
          <Badge label="Not synced yet" tone="muted" />
        )}
      </View>

      <Text style={muted}>
        Keeps this project&apos;s work items in step with the task files in its repository. The Hub
        runs the command in a fresh checkout of the default branch, without a shell, whenever that
        branch moves. The code it runs comes from that branch and is not sandboxed.
      </Text>

      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
        <View style={{ flex: 1, minWidth: 200, gap: 4 }}>
          <Text style={muted}>Export command</Text>
          <BridgeTextInput
            value={command}
            onChangeText={setCommand}
            placeholder="python3 scripts/bridge_tasks.py --ref HEAD"
            placeholderTextColor={colors.textMuted}
            autoCapitalize="none"
            autoCorrect={false}
            style={[typography.mono, inputStyle]}
          />
        </View>
        <View style={{ width: 120, gap: 4 }}>
          <Text style={muted}>Timeout (sec)</Text>
          <BridgeTextInput
            value={timeout}
            onChangeText={setTimeoutText}
            placeholder="300"
            placeholderTextColor={colors.textMuted}
            keyboardType="number-pad"
            style={[typography.mono, inputStyle]}
          />
        </View>
      </View>
      {formError ? (
        <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
          {formError}
        </Text>
      ) : null}

      <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
        <ActionButton
          label="Save command"
          primary
          disabled={saving || !dirty || !command.trim()}
          onPress={() => void handleSave()}
        />
        {config ? (
          <>
            <ActionButton
              label={running ? 'Syncing…' : 'Sync now'}
              disabled={busy || running || dirty}
              onPress={() => void act(() => api.syncTasksNow(projectSlug), 'Failed to start a sync')}
            />
            <ActionButton label="Turn off" disabled={saving} onPress={() => void onSave(null)} />
          </>
        ) : null}
      </View>

      {state?.last_error ? (
        <View
          style={{
            padding: spacing.sm,
            borderRadius: radius.sm,
            backgroundColor: colors.surfaceRaised,
            borderWidth: 1,
            borderColor: colors.danger,
            gap: 4,
          }}
        >
          <Text style={[typography.caption, { color: colors.danger, fontWeight: '700' }]}>
            {state.last_error_at
              ? `Last attempt failed ${formatRelativeTime(state.last_error_at)}. Nothing was changed.`
              : 'The last attempt failed. Nothing was changed.'}
          </Text>
          <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
            {state.last_error}
          </Text>
        </View>
      ) : null}

      {report && state?.synced_at ? (
        <View style={{ gap: 4 }}>
          <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
            {`Last synced ${formatRelativeTime(state.synced_at)} at ${report.commit.slice(0, 8)}`}
          </Text>
          <Text style={muted}>{counts(report)}</Text>
          {report.missing.length > 0 ? (
            <Text selectable style={muted}>
              {`No longer in the task files (left as they are): ${listed(report.missing)}`}
            </Text>
          ) : null}
          {report.dropped_blockers.length > 0 ? (
            <Text selectable style={muted}>
              {`Blockers not recorded: ${listed(
                report.dropped_blockers.map((d) => `${d.task} ← ${d.blocker}`),
              )}`}
            </Text>
          ) : null}
        </View>
      ) : null}

      {state?.commit && state.last_error ? (
        <View style={{ gap: 4, alignItems: 'flex-start' }}>
          <Text style={muted}>
            If the default branch&apos;s history was rewritten, forget the last synced commit and
            sync again.
          </Text>
          <ActionButton
            label="Reset last synced commit"
            disabled={busy || running}
            onPress={() => void act(() => api.resetTaskSync(projectSlug), 'Failed to reset')}
          />
        </View>
      ) : null}
    </SettingsSectionCard>
  );
}
