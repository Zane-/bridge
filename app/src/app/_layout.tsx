import { Image } from 'expo-image';
import * as Notifications from 'expo-notifications';
import {
  DarkTheme,
  DefaultTheme,
  Stack,
  ThemeProvider,
  usePathname,
  useRouter,
} from 'expo-router';
import * as SplashScreen from 'expo-splash-screen';
import { StatusBar } from 'expo-status-bar';
import React, { useCallback, useEffect, useMemo, useRef } from 'react';
import { Platform, View } from 'react-native';
import { GestureHandlerRootView } from 'react-native-gesture-handler';
import { KeyboardProvider } from 'react-native-keyboard-controller';
import Animated, { FadeIn } from 'react-native-reanimated';
import {
  SafeAreaInsetsContext,
  SafeAreaProvider,
  useSafeAreaInsets,
} from 'react-native-safe-area-context';

import { AuthGate } from '@/components/auth-gate';
import { BridgeLoader } from '@/components/bridge-loader';
import { ComposerBubbleMenuProvider } from '@/components/composer-bubble-menu';
import { FilesViewModal } from '@/components/files-view-modal';
import { QuickRefSheet } from '@/components/quick-ref-sheet';
import { SelectTextProvider } from '@/components/select-text-modal';
import { ToastHost } from '@/components/toast-host';
import { PersistentCallBar, useIsCallBarVisible } from '@/components/voice/call-bar';
import { WhatsNewModal } from '@/components/whats-new-modal';
import {
  configureForegroundNotificationHandler,
  resolveNotificationDeepLink,
} from '@/lib/notifications';
import { NotificationTapDeduper } from '@/lib/project-switch';
import { BridgeStoreProvider, useBridgeStore } from '@/state/bridge-store';
import { VoiceStoreProvider } from '@/state/voice-store';
import { AppThemeProvider, useAppTheme } from '@/theme';

const SPLASH_LOGO = require('@/assets/images/splash-icon.png');
const SPLASH_BG = '#0b0f19';
const LOADER_FADE_IN = FadeIn.duration(220);

void SplashScreen.preventAutoHideAsync().catch(() => {});
configureForegroundNotificationHandler();

function AppNavigator() {
  const { colors, mode } = useAppTheme();
  const insets = useSafeAreaInsets();
  const showCallBar = useIsCallBarVisible();
  const stackInsets = useMemo(
    () => (showCallBar ? { ...insets, top: 0 } : insets),
    [insets, showCallBar],
  );
  const router = useRouter();
  const pathname = usePathname();
  const pathnameRef = useRef(pathname);
  pathnameRef.current = pathname;
  const {
    authPhase,
    activeProject,
    activeProjectSlug,
    selectProject,
    setActiveChannel,
    inspectedRunId,
    inspectedRunNonce,
    closeRunInspector,
    openedFileAttachment,
    closeFileAttachment,
  } = useBridgeStore();

  const prevPathnameRef = useRef(pathname);
  useEffect(() => {
    const prev = prevPathnameRef.current;
    prevPathnameRef.current = pathname;
    if (prev === '/run-inspector' && pathname !== '/run-inspector') {
      closeRunInspector();
    }
  }, [closeRunInspector, pathname]);

  const lastHandledRunNonceRef = useRef(inspectedRunNonce);
  useEffect(() => {
    if (inspectedRunNonce === lastHandledRunNonceRef.current) return;
    lastHandledRunNonceRef.current = inspectedRunNonce;
    if (!inspectedRunId) return;
    if (pathnameRef.current === '/run-inspector') {
      router.setParams({ id: inspectedRunId });
    } else {
      router.push(`/run-inspector?id=${encodeURIComponent(inspectedRunId)}` as never);
    }
  }, [inspectedRunId, inspectedRunNonce, router]);

  const activeProjectSlugRef = useRef(activeProjectSlug);
  activeProjectSlugRef.current = activeProjectSlug;
  const notificationDeduperRef = useRef<NotificationTapDeduper | null>(null);
  if (!notificationDeduperRef.current) {
    notificationDeduperRef.current = new NotificationTapDeduper();
  }

  useEffect(() => {
    if (authPhase !== 'authenticated' || Platform.OS === 'web') return undefined;
    let cancelled = false;

    const clearLastResponse = () => {
      try {
        if (typeof Notifications.clearLastNotificationResponse === 'function') {
          Notifications.clearLastNotificationResponse();
        } else if (typeof Notifications.clearLastNotificationResponseAsync === 'function') {
          void Notifications.clearLastNotificationResponseAsync().catch(() => {});
        }
      } catch {
        // Non-fatal on runtimes without clearLastNotificationResponse support.
      }
    };

    const handleNotificationResponse = (
      res: Notifications.NotificationResponse | null | undefined,
    ) => {
      if (cancelled || !res) return;
      if (!notificationDeduperRef.current?.claim(res)) return;
      clearLastResponse();
      const data = res.notification?.request?.content?.data as
        | Record<string, unknown>
        | undefined;
      const target = resolveNotificationDeepLink(data);
      if (!target) return;
      const navigate = () => {
        if (cancelled) return;
        if (target.projectSlug && activeProjectSlugRef.current !== target.projectSlug) {
          return;
        }
        if (target.channel) {
          setActiveChannel(target.channel);
        }
        router.push(target.pathname as never);
      };
      if (target.projectSlug && target.projectSlug !== activeProjectSlugRef.current) {
        void selectProject(target.projectSlug).finally(navigate);
      } else {
        navigate();
      }
    };

    void Notifications.getLastNotificationResponseAsync()
      .then((res) => {
        handleNotificationResponse(res);
      })
      .catch(() => {});

    const sub = Notifications.addNotificationResponseReceivedListener((res) => {
      handleNotificationResponse(res);
    });
    return () => {
      cancelled = true;
      sub.remove();
    };
  }, [authPhase, router, selectProject, setActiveChannel]);

  const splashHiddenRef = useRef(false);
  const hideNativeSplashOnce = useCallback(() => {
    if (splashHiddenRef.current) return;
    splashHiddenRef.current = true;
    void SplashScreen.hideAsync().catch(() => {});
  }, []);

  useEffect(() => {
    if (authPhase !== 'checking') {
      hideNativeSplashOnce();
    }
  }, [authPhase, hideNativeSplashOnce]);

  const navTheme =
    mode === 'dark'
      ? {
          ...DarkTheme,
          colors: {
            ...DarkTheme.colors,
            primary: colors.accent,
            background: colors.canvas,
            card: colors.surface,
            text: colors.text,
            border: colors.border,
          },
        }
      : {
          ...DefaultTheme,
          colors: {
            ...DefaultTheme.colors,
            primary: colors.accent,
            background: colors.canvas,
            card: colors.surface,
            text: colors.text,
            border: colors.border,
          },
        };

  return (
    <ThemeProvider value={navTheme}>
      <StatusBar style={mode === 'dark' ? 'light' : 'dark'} />
      {authPhase === 'checking' ? (
        <View
          style={{
            flex: 1,
            backgroundColor: SPLASH_BG,
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          <Image
            source={SPLASH_LOGO}
            style={{ width: 120, height: 120 }}
            contentFit="contain"
            onLoad={hideNativeSplashOnce}
          />
          <Animated.View
            entering={LOADER_FADE_IN}
            style={{
              position: 'absolute',
              top: '50%',
              marginTop: 84,
              alignItems: 'center',
            }}
          >
            <BridgeLoader size="md" accessibilityLabel="Connecting to Bridge" />
          </Animated.View>
        </View>
      ) : authPhase === 'unauthenticated' ? (
        <AuthGate />
      ) : (
        <View style={{ flex: 1, backgroundColor: colors.canvas }}>
          {showCallBar ? <PersistentCallBar /> : null}
          <SafeAreaInsetsContext.Provider value={stackInsets}>
            <Stack
              screenOptions={{
                headerShown: false,
                contentStyle: { backgroundColor: colors.canvas },
              }}
            >
              <Stack.Screen name="(tabs)" />
              <Stack.Screen name="thread/[id]" />
              <Stack.Screen name="goal/[id]" />
              <Stack.Screen
                name="new-thread"
                options={{ presentation: 'modal' }}
              />
              <Stack.Screen
                name="item/[id]"
                options={{ presentation: 'modal' }}
              />
              <Stack.Screen
                name="run-inspector"
                options={{ presentation: 'modal' }}
              />
              <Stack.Screen
                name="hub"
                options={{ presentation: 'modal' }}
              />
              <Stack.Screen name="call/index" />
              <Stack.Screen name="call/[id]" />
            </Stack>
          </SafeAreaInsetsContext.Provider>
          <QuickRefSheet />
          <WhatsNewModal />
          {openedFileAttachment || activeProjectSlug ? (
            <FilesViewModal
              visible={openedFileAttachment !== null}
              onClose={closeFileAttachment}
              projectSlug={openedFileAttachment?.projectSlug || activeProjectSlug}
              title={activeProject?.name ? `${activeProject.name} Files` : 'Project Files'}
              subtitle="Searchable index of mockups, plans, & artifacts"
              initialAttachment={openedFileAttachment}
            />
          ) : null}
        </View>
      )}
      <ToastHost />
    </ThemeProvider>
  );
}

export default function RootLayout() {
  return (
    <GestureHandlerRootView style={{ flex: 1 }}>
      <KeyboardProvider enabled={Platform.OS !== 'web'}>
        <SafeAreaProvider>
          <AppThemeProvider>
            <BridgeStoreProvider>
              <VoiceStoreProvider>
                <ComposerBubbleMenuProvider>
                  <SelectTextProvider>
                    <AppNavigator />
                  </SelectTextProvider>
                </ComposerBubbleMenuProvider>
              </VoiceStoreProvider>
            </BridgeStoreProvider>
          </AppThemeProvider>
        </SafeAreaProvider>
      </KeyboardProvider>
    </GestureHandlerRootView>
  );
}
