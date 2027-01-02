import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeSwitch } from '@/components/bridge-switch';
import { ApiError } from '@/lib/api';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { UpdateStatus, UpdateStep } from '@/types/bridge';

import { SettingsGroup, SettingsRow, SettingsSectionCard } from './settings-primitives';

const POLL_MS = 3000;
const SHOWN_COMMITS = 8;

const STEP_LOOK = {
  running: { icon: 'clock', tone: 'accent' },
  done: { icon: 'check-circle', tone: 'success' },
  failed: { icon: 'x-circle', tone: 'danger' },
} as const;

const JOB_TITLE = {
  running: 'Updating…',
  restarting: 'Restarting the hub…',
  succeeded: 'Updated',
  failed: 'Update failed',
  interrupted: 'Update interrupted',
};

function errorText(err: unknown): string {
  if (err instanceof ApiError && err.status === 404) {
    return 'This hub is older than the app and can’t update itself yet. Update it by hand once.';
  }
  return err instanceof Error ? err.message : 'Could not reach the hub';
}

function ActionButton({
  label,
  onPress,
  disabled = false,
  primary = false,
}: {
  label: string;
  onPress: () => void;
  disabled?: boolean;
  primary?: boolean;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityState={{ disabled }}
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        minHeight: MIN_TOUCH_TARGET,
        alignItems: 'center',
        justifyContent: 'center',
        borderRadius: radius.md,
        borderWidth: 1,
        borderColor: primary ? colors.accentBorder : colors.border,
        backgroundColor: primary ? colors.accentSoft : colors.surface,
        opacity: disabled ? 0.5 : pressed ? 0.8 : 1,
      })}
    >
      <Text
        style={[
          typography.subhead,
          { color: primary ? colors.accent : colors.text, fontWeight: '600' },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );
}

export function UpdateSettingsSection() {
  const { colors } = useAppTheme();
  const { api, caller } = useBridgeStore();
  const isOwner = caller?.role === 'admin';

  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [includeHub, setIncludeHub] = useState(true);
  // Devices are chosen by exclusion, so a newly paired one is included.
  const [skipped, setSkipped] = useState<ReadonlySet<string>>(new Set());

  const jobState = status?.job?.state;
  const working = jobState === 'running' || jobState === 'restarting';
  const wasWorking = useRef(false);

  const load = useCallback(
    async (check: boolean) => {
      setBusy(true);
      try {
        const next = await api.getUpdateStatus(check);
        // While a job runs the hub leaves the checkout and devices alone, so keep what we had.
        setStatus((previous) =>
          previous && (next.job?.state === 'running' || next.job?.state === 'restarting')
            ? { ...previous, job: next.job }
            : next,
        );
        setError(null);
      } catch (err) {
        setError(errorText(err));
      } finally {
        setBusy(false);
      }
    },
    [api],
  );

  useEffect(() => {
    if (isOwner) void load(true);
  }, [isOwner, load]);

  useEffect(() => {
    if (!working) {
      if (wasWorking.current) void load(true);
      wasWorking.current = false;
      return undefined;
    }
    wasWorking.current = true;
    const timer = setInterval(() => void load(false), POLL_MS);
    return () => clearInterval(timer);
  }, [working, load]);

  if (!isOwner) {
    return (
      <SettingsSectionCard>
        <Text style={[typography.body, { color: colors.textSecondary }]}>
          Only the hub owner can update Bridge.
        </Text>
      </SettingsSectionCard>
    );
  }

  const devices = status?.devices ?? [];
  const chosen = devices.filter((d) => d.reachable && !skipped.has(d.udid));
  const incoming = status?.incoming ?? [];
  const nothingChosen = !includeHub && chosen.length === 0;

  const toggleDevice = (udid: string, on: boolean) => {
    setConfirming(false);
    setSkipped((previous) => {
      const next = new Set(previous);
      if (on) next.delete(udid);
      else next.add(udid);
      return next;
    });
  };

  const start = async () => {
    setConfirming(false);
    setBusy(true);
    try {
      const job = await api.startUpdate(
        includeHub,
        chosen.map((d) => d.udid),
      );
      setStatus((previous) => (previous ? { ...previous, job } : previous));
      setError(null);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const stepRow = (step: UpdateStep, index: number) => (
    <SettingsRow
      key={`${index}-${step.name}`}
      isFirst={index === 0}
      icon={STEP_LOOK[step.state].icon}
      iconTone={STEP_LOOK[step.state].tone}
      title={step.name}
      subtitle={step.detail ?? undefined}
      subtitleNumberOfLines={null}
    />
  );

  const job = status?.job;

  return (
    <View style={{ gap: spacing.lg }}>
      {error ? (
        <Text selectable style={[typography.caption, { color: colors.danger }]}>
          {working ? `Waiting for the hub to come back. ${error}` : error}
        </Text>
      ) : null}

      {status && !status.supported ? (
        <SettingsSectionCard>
          <Text selectable style={[typography.body, { color: colors.textSecondary }]}>
            This hub can’t update itself: {status.unsupported_reason}
          </Text>
        </SettingsSectionCard>
      ) : null}

      {status?.supported ? (
        <>
          <SettingsGroup
            title={incoming.length ? `${incoming.length} new changes` : 'No new changes'}
            footer={status.source_dir ? `Built from ${status.source_dir}` : undefined}
          >
            <SettingsRow
              isFirst
              icon="code-branch"
              iconTone={incoming.length ? 'accent' : 'success'}
              title={incoming.length ? 'Update available' : 'Up to date'}
              subtitle={`Running ${status.running_sha?.slice(0, 7) ?? 'an unknown build'}`}
              value={status.branch ?? undefined}
            />
            {incoming.slice(0, SHOWN_COMMITS).map((commit) => (
              <Text
                key={commit.sha}
                numberOfLines={1}
                style={[
                  typography.caption,
                  {
                    color: colors.textSecondary,
                    paddingHorizontal: spacing.lg,
                    paddingBottom: spacing.xs,
                  },
                ]}
              >
                {commit.subject}
              </Text>
            ))}
            {incoming.length > SHOWN_COMMITS ? (
              <Text
                style={[
                  typography.caption,
                  {
                    color: colors.textMuted,
                    paddingHorizontal: spacing.lg,
                    paddingBottom: spacing.sm,
                  },
                ]}
              >
                and {incoming.length - SHOWN_COMMITS} more
              </Text>
            ) : null}
          </SettingsGroup>

          {[status.blocker, status.check_error].map((problem) =>
            problem ? (
              <Text key={problem} selectable style={[typography.caption, { color: colors.warning }]}>
                {problem}
              </Text>
            ) : null,
          )}

          <SettingsGroup
            title="What to update"
            footer={
              status.devices_error ??
              'Devices are the iPhones and iPads paired with the hub’s Mac. Keep them unlocked. Installing closes the app on that device.'
            }
          >
            <SettingsRow
              isFirst
              icon="hub"
              title="Hub and web app"
              subtitle={
                status.restart === 'manual'
                  ? 'You will need to restart the hub afterwards'
                  : 'The hub restarts when it is done'
              }
              right={
                <BridgeSwitch
                  accessibilityLabel="Update the hub and web app"
                  value={includeHub}
                  disabled={working}
                  onValueChange={(on) => {
                    setConfirming(false);
                    setIncludeHub(on);
                  }}
                />
              }
            />
            {devices.map((device) => (
              <SettingsRow
                key={device.udid}
                icon="broadcast"
                iconTone={device.reachable ? 'accent' : 'neutral'}
                title={device.name}
                subtitle={
                  device.reachable
                    ? `${device.model} · iOS ${device.os_version}`
                    : 'Not reachable from the hub’s Mac'
                }
                right={
                  <BridgeSwitch
                    accessibilityLabel={`Install on ${device.name}`}
                    value={device.reachable && !skipped.has(device.udid)}
                    disabled={working || !device.reachable}
                    onValueChange={(on) => toggleDevice(device.udid, on)}
                  />
                }
              />
            ))}
          </SettingsGroup>

          {confirming ? (
            <View style={{ gap: spacing.xs }}>
              {includeHub && status.active_runs > 0 ? (
                <Text style={[typography.caption, { color: colors.warning }]}>
                  {status.active_runs} agent turn(s) are running. Restarting the hub cuts them off.
                </Text>
              ) : null}
              <ActionButton primary label="Confirm update" onPress={() => void start()} />
              <ActionButton label="Cancel" onPress={() => setConfirming(false)} />
            </View>
          ) : (
            <ActionButton
              primary
              label={incoming.length ? 'Update Bridge' : 'Rebuild and reinstall'}
              disabled={busy || working || nothingChosen || Boolean(status.blocker)}
              onPress={() => setConfirming(true)}
            />
          )}
        </>
      ) : null}

      {job ? (
        <View style={{ gap: spacing.xs }}>
          <SettingsGroup title={JOB_TITLE[job.state]} footer={job.message ?? undefined}>
            {job.steps.map(stepRow)}
          </SettingsGroup>
          {job.state !== 'succeeded' && job.log_tail.length > 0 ? (
            <SettingsSectionCard>
              <Text selectable style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                {job.log_tail.slice(-12).join('\n')}
              </Text>
            </SettingsSectionCard>
          ) : null}
          {job.state === 'succeeded' && Platform.OS === 'web' ? (
            <ActionButton label="Reload this page" onPress={() => window.location.reload()} />
          ) : null}
        </View>
      ) : null}

      {busy && !status ? <BridgeLoader size="sm" tone="accent" accessibilityLabel="Checking" /> : null}
      <ActionButton
        label="Check for updates"
        disabled={busy || working}
        onPress={() => void load(true)}
      />
    </View>
  );
}
