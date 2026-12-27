import * as Application from 'expo-application';
import * as Device from 'expo-device';
import * as Notifications from 'expo-notifications';
import { Platform } from 'react-native';

export type PushPermissionState = 'granted' | 'denied' | 'undetermined' | 'unsupported';

export interface NativePushRegistrationPayload {
  platform: 'ios' | 'android';
  device_token: string;
  bundle_id: string;
  sandbox: boolean;
  device_name?: string;
}

export interface NotificationDeepLink {
  pathname: string;
  projectSlug?: string;
  channel?: string;
}

let handlerConfigured = false;

/**
 * Configures foreground iOS/Android notification presentation once at app startup so alerts
 * from other threads or test pushes appear cleanly as native banners.
 */
export function configureForegroundNotificationHandler(): void {
  if (Platform.OS === 'web' || handlerConfigured) return;
  handlerConfigured = true;
  Notifications.setNotificationHandler({
    handleNotification: async () => ({
      shouldShowBanner: true,
      shouldShowList: true,
      shouldPlaySound: true,
      shouldSetBadge: true,
    }),
  });
}

export async function getNotificationPermissionState(): Promise<PushPermissionState> {
  if (Platform.OS === 'web') return 'unsupported';
  try {
    const existing = await Notifications.getPermissionsAsync();
    if (existing.granted) return 'granted';
    if (existing.canAskAgain === false || existing.status === 'denied') return 'denied';
    return 'undetermined';
  } catch {
    return 'unsupported';
  }
}

/**
 * Requests OS notification permission (when `promptIfNeeded` is true) and reads the raw native
 * APNs hex device token + actual native bundle ID for direct Hub APNs delivery.
 */
export async function fetchNativePushRegistration(
  promptIfNeeded: boolean,
): Promise<{
  permission: PushPermissionState;
  registration: NativePushRegistrationPayload | null;
  error?: string;
}> {
  if (Platform.OS !== 'ios' && Platform.OS !== 'android') {
    return { permission: 'unsupported', registration: null };
  }

  let perm = await Notifications.getPermissionsAsync();
  if (!perm.granted && promptIfNeeded) {
    perm = await Notifications.requestPermissionsAsync({
      ios: {
        allowAlert: true,
        allowBadge: true,
        allowSound: true,
      },
    });
  }

  if (!perm.granted) {
    const state: PushPermissionState =
      perm.canAskAgain === false || perm.status === 'denied' ? 'denied' : 'undetermined';
    return {
      permission: state,
      registration: null,
      error:
        state === 'denied'
          ? 'Notifications are disabled in iOS Settings for Bridge.'
          : undefined,
    };
  }

  if (!Device.isDevice) {
    return {
      permission: 'granted',
      registration: null,
      error: 'Push device tokens require a physical iOS device (not Simulator).',
    };
  }

  try {
    const tokenRes = await Notifications.getDevicePushTokenAsync();
    const rawToken = typeof tokenRes.data === 'string' ? tokenRes.data.trim() : '';
    if (!rawToken) {
      return {
        permission: 'granted',
        registration: null,
        error: 'iOS returned an empty APNs device token.',
      };
    }

    const bundleId = (Application.applicationId || 'com.zanebilous.bridge').trim();
    const deviceName = Device.deviceName || Device.modelName || undefined;

    return {
      permission: 'granted',
      registration: {
        platform: Platform.OS === 'ios' ? 'ios' : 'android',
        device_token: rawToken,
        bundle_id: bundleId,
        // Xcode development/Release-dev builds use APNs sandbox; Hub auto-falls back to prod if needed.
        sandbox: true,
        device_name: deviceName,
      },
    };
  } catch (err) {
    return {
      permission: 'granted',
      registration: null,
      error:
        err instanceof Error
          ? err.message
          : 'Could not obtain APNs device token from iOS.',
    };
  }
}

/** Fires an immediate local iOS notification banner to verify permissions, sound, and deep-linking. */
export async function scheduleLocalTestNotification(): Promise<void> {
  if (Platform.OS === 'web') return;
  await Notifications.scheduleNotificationAsync({
    content: {
      title: 'Bridge Local Alert Test',
      subtitle: 'iOS Notifications',
      body: 'Banners, sound, and tap routing are active on this device.',
      sound: 'default',
      data: {
        bridge: {
          category: 'test',
          project_slug: 'bridge',
        },
      },
    },
    trigger: null,
  });
}

export async function syncAppIconBadge(count: number): Promise<void> {
  if (Platform.OS === 'web') return;
  try {
    await Notifications.setBadgeCountAsync(Math.max(0, Math.floor(count)));
  } catch {
    // Non-fatal on devices without badge permission.
  }
}

/** Extracts an Expo Router navigation target from an incoming APNs or local notification payload. */
export function resolveNotificationDeepLink(
  data: Record<string, unknown> | undefined | null,
): NotificationDeepLink | null {
  if (!data || typeof data !== 'object') return null;
  const meta =
    data.bridge && typeof data.bridge === 'object'
      ? (data.bridge as Record<string, unknown>)
      : data;

  const projectSlug = typeof meta.project_slug === 'string' ? meta.project_slug : undefined;
  const threadId = typeof meta.thread_id === 'string' ? meta.thread_id : undefined;
  const itemId = typeof meta.item_id === 'string' ? meta.item_id : undefined;
  const approvalId = typeof meta.approval_id === 'string' ? meta.approval_id : undefined;
  const channel = typeof meta.channel === 'string' ? meta.channel : undefined;

  if (approvalId) {
    return { pathname: '/(tabs)', projectSlug };
  }
  if (threadId) {
    return { pathname: `/thread/${encodeURIComponent(threadId)}`, projectSlug };
  }
  if (itemId) {
    return { pathname: `/item/${encodeURIComponent(itemId)}`, projectSlug };
  }
  if (channel && !channel.startsWith('thread:') && !channel.startsWith('item:')) {
    return { pathname: '/(tabs)/chat', projectSlug, channel };
  }
  return { pathname: '/(tabs)', projectSlug };
}
