import * as Haptics from 'expo-haptics';
import * as Linking from 'expo-linking';
import React, { useCallback, useEffect, useState } from 'react';
import { Platform, Pressable, Text, View } from 'react-native';

import { BridgeSwitch } from '@/components/bridge-switch';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import {
  SettingsGroup,
  SettingsRow,
  SettingsSectionCard,
} from '@/components/settings/settings-primitives';
import {
  getNotificationPermissionState,
  scheduleLocalTestNotification,
  type PushPermissionState,
} from '@/lib/notifications';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { NotificationPreferences } from '@/types/bridge';

type PrefToggleKey = 'enabled' | 'direct_mentions' | 'followed_threads' | 'prs_merged' | 'needs_you';

const DEFAULT_PREFS: NotificationPreferences = {
  agent_id: '',
  enabled: true,
  direct_mentions: true,
  followed_threads: true,
  prs_merged: true,
  needs_you: true,
  updated_at: '',
};

export function NotificationsSettingsSection() {
  const { colors } = useAppTheme();
  const {
    notificationPrefs,
    apnsStatus,
    pushDevices,
    refreshNotificationSettings,
    updateNotificationPrefs,
    enableDevicePushNotifications,
    sendTestPush,
    copyText,
    showToast,
  } = useBridgeStore();

  const [permission, setPermission] = useState<PushPermissionState>(
    Platform.OS === 'web' ? 'unsupported' : 'undetermined',
  );
  const [busyEnable, setBusyEnable] = useState(false);
  const [busyTestPush, setBusyTestPush] = useState(false);
  const [busyLocalTest, setBusyLocalTest] = useState(false);
  const [savingKey, setSavingKey] = useState<PrefToggleKey | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);

  const prefs = notificationPrefs ?? DEFAULT_PREFS;

  const refreshAllStatus = useCallback(async () => {
    const [perm] = await Promise.all([
      getNotificationPermissionState(),
      refreshNotificationSettings(),
    ]);
    setPermission(perm);
  }, [refreshNotificationSettings]);

  useEffect(() => {
    void refreshAllStatus();
  }, [refreshAllStatus]);

  const handleToggle = async (key: PrefToggleKey, nextVal: boolean) => {
    if (savingKey) return;
    setSavingKey(key);
    try {
      await updateNotificationPrefs({ [key]: nextVal });
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to save preference', 'danger');
    } finally {
      setSavingKey(null);
    }
  };

  const handleEnablePush = async () => {
    if (busyEnable) return;
    setBusyEnable(true);
    setStatusError(null);
    try {
      const res = await enableDevicePushNotifications(true);
      setPermission(res.permission);
      if (res.registered) {
        showToast('iOS device registered for push notifications', 'success');
      } else if (res.error) {
        setStatusError(res.error);
        showToast(res.error, 'warning');
      }
    } finally {
      setBusyEnable(false);
    }
  };

  const handleSendTestPush = async () => {
    if (busyTestPush) return;
    setBusyTestPush(true);
    try {
      await sendTestPush();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Test push failed', 'danger');
    } finally {
      setBusyTestPush(false);
    }
  };

  const handleLocalAlertTest = async () => {
    if (busyLocalTest) return;
    setBusyLocalTest(true);
    try {
      if (permission !== 'granted') {
        const res = await enableDevicePushNotifications(true);
        setPermission(res.permission);
        if (res.permission !== 'granted') {
          showToast('Enable notification permissions first', 'warning');
          return;
        }
      }
      await scheduleLocalTestNotification();
      if (Platform.OS === 'ios') {
        void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
      }
      showToast('Local iOS alert fired', 'success');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Could not fire local alert', 'danger');
    } finally {
      setBusyLocalTest(false);
    }
  };

  const apnsEnvSnippet = [
    '# Place your Apple APNs .p8 key at ~/.local/share/bridge/apns.p8',
    'BRIDGE_APNS_KEY_PATH=/Users/<YOUR_USER>/.local/share/bridge/apns.p8',
    'BRIDGE_APNS_KEY_ID=<YOUR_10_CHAR_KEY_ID>',
    'BRIDGE_APNS_TEAM_ID=5JJEQPGEML',
  ].join('\n');

  const isNative = Platform.OS !== 'web';
  const iosDevices = pushDevices.filter((d) => d.platform === 'ios');

  return (
    <View style={{ gap: spacing.lg }}>
      {/* Primary Enable Notifications Toggle */}
      <SettingsGroup>
        <SettingsRow
          isFirst
          icon="bell"
          iconTone={prefs.enabled ? 'accent' : 'neutral'}
          title="Enable Notifications"
          subtitle={
            prefs.enabled
              ? 'Deliver configured alerts to your iOS devices'
              : 'All notifications paused for your account'
          }
          right={
            <BridgeSwitch
              value={prefs.enabled}
              disabled={savingKey === 'enabled'}
              onValueChange={(v) => void handleToggle('enabled', v)}
            />
          }
        />
      </SettingsGroup>

      {/* Granular Event Categories */}
      <SettingsGroup
        title="Notify Me For"
        footer="Preferences are stored on your Bridge Hub and apply immediately across all projects."
      >
        <SettingsRow
          isFirst
          icon="user"
          iconTone="accent"
          title="Direct Mentions"
          subtitle="@mentions of you and @all across channels, threads, and tasks"
          right={
            <BridgeSwitch
              value={prefs.direct_mentions}
              disabled={!prefs.enabled || savingKey === 'direct_mentions'}
              onValueChange={(v) => void handleToggle('direct_mentions', v)}
            />
          }
        />
        <SettingsRow
          icon="chat"
          iconTone="accent"
          title="Followed Threads"
          subtitle="New replies in forum threads you are following"
          right={
            <BridgeSwitch
              value={prefs.followed_threads}
              disabled={!prefs.enabled || savingKey === 'followed_threads'}
              onValueChange={(v) => void handleToggle('followed_threads', v)}
            />
          }
        />
        <SettingsRow
          icon="code-branch"
          iconTone="success"
          title="PRs Merged"
          subtitle="When tracked pull requests merge into main"
          right={
            <BridgeSwitch
              value={prefs.prs_merged}
              disabled={!prefs.enabled || savingKey === 'prs_merged'}
              onValueChange={(v) => void handleToggle('prs_merged', v)}
            />
          }
        />
        <SettingsRow
          icon="alert"
          iconTone="warning"
          title="Needs You"
          subtitle="Approval/decision cards, paused sessions, blocked or changes-requested PRs"
          right={
            <BridgeSwitch
              value={prefs.needs_you}
              disabled={!prefs.enabled || savingKey === 'needs_you'}
              onValueChange={(v) => void handleToggle('needs_you', v)}
            />
          }
        />
      </SettingsGroup>

      {/* Device & APNs Delivery Status */}
      <SettingsSectionCard>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
            flexWrap: 'wrap',
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            <Icon name="bell" size={16} color={colors.accent} filled />
            <Text style={[typography.headline, { color: colors.text }]}>
              iOS Push Delivery
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            {isNative ? (
              <Badge
                label={
                  permission === 'granted'
                    ? 'iOS Allowed'
                    : permission === 'denied'
                      ? 'iOS Denied'
                      : 'Permission Off'
                }
                tone={
                  permission === 'granted'
                    ? 'success'
                    : permission === 'denied'
                      ? 'danger'
                      : 'warning'
                }
              />
            ) : null}
            {apnsStatus ? (
              <Badge
                label={apnsStatus.configured ? 'APNs Ready' : 'APNs Key Needed'}
                tone={apnsStatus.configured ? 'success' : 'warning'}
              />
            ) : null}
          </View>
        </View>

        <Text style={[typography.caption, { color: colors.textSecondary }]}>
          {isNative
            ? iosDevices.length > 0
              ? `Registered ${iosDevices.length} iOS device${iosDevices.length === 1 ? '' : 's'} (${iosDevices
                  .map((d) => `${d.device_name || 'iPhone'} · ${d.token_preview}`)
                  .join(', ')}).`
              : 'Enable iOS notifications to register your iPhone APNs token directly with your Bridge Hub.'
            : 'Configure which Bridge events send push notifications to your registered iOS devices.'}
        </Text>

        {statusError ? (
          <Text style={[typography.caption, { color: colors.danger }]}>{statusError}</Text>
        ) : null}

        {isNative ? (
          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.sm }}>
            {permission === 'denied' ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => void Linking.openSettings()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 9,
                  borderRadius: radius.sm,
                  backgroundColor: colors.warningSoft,
                  borderWidth: 1,
                  borderColor: colors.warningBorder,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Icon name="external-link" size={14} color={colors.warning} />
                <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                  Open iOS Settings
                </Text>
              </Pressable>
            ) : (
              <Pressable
                accessibilityRole="button"
                disabled={busyEnable}
                onPress={() => void handleEnablePush()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 9,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: busyEnable ? 0.55 : pressed ? 0.82 : 1,
                })}
              >
                {busyEnable ? (
                  <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Enabling notifications" />
                ) : (
                  <Icon name="bell" size={14} color={colors.onAccent} filled />
                )}
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  {iosDevices.length > 0 ? 'Refresh APNs Token' : 'Enable iOS Push'}
                </Text>
              </Pressable>
            )}

            <Pressable
              accessibilityRole="button"
              disabled={busyLocalTest}
              onPress={() => void handleLocalAlertTest()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                paddingHorizontal: spacing.md,
                paddingVertical: 9,
                borderRadius: radius.sm,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
                opacity: busyLocalTest ? 0.55 : pressed ? 0.78 : 1,
              })}
            >
              {busyLocalTest ? (
                <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Sending local test" />
              ) : (
                <Icon name="sparkles" size={14} color={colors.accent} />
              )}
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                Test Local Banner
              </Text>
            </Pressable>

            {apnsStatus?.configured && iosDevices.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                disabled={busyTestPush}
                onPress={() => void handleSendTestPush()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 6,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 9,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: busyTestPush ? 0.55 : pressed ? 0.78 : 1,
                })}
              >
                {busyTestPush ? (
                  <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Sending test push" />
                ) : (
                  <Icon name="send" size={14} color={colors.accent} />
                )}
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                  Send Test APNs Push
                </Text>
              </Pressable>
            ) : null}
          </View>
        ) : null}

        {apnsStatus && !apnsStatus.configured ? (
          <View
            style={{
              backgroundColor: colors.canvas,
              borderRadius: radius.sm,
              borderWidth: 1,
              borderColor: colors.border,
              padding: spacing.sm + 2,
              gap: 6,
            }}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.xs,
              }}
            >
              <Text style={[typography.caption, { color: colors.warning, fontWeight: '700' }]}>
                One-time Hub APNs key setup (for lock-screen push)
              </Text>
              <Pressable
                accessibilityRole="button"
                onPress={() => void copyText(apnsEnvSnippet, 'Copied APNs .env snippet')}
                style={{
                  paddingHorizontal: 8,
                  paddingVertical: 3,
                  borderRadius: radius.xs,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                }}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                  Copy
                </Text>
              </Pressable>
            </View>
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Create an APNs Key (.p8) in Apple Developer Portal → Keys, save it to{' '}
              {apnsStatus.key_path}, add these lines to .env, and restart Bridge Hub:
            </Text>
            <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 11 }]}>
              {apnsEnvSnippet}
            </Text>
          </View>
        ) : null}
      </SettingsSectionCard>
    </View>
  );
}
