import { Image } from 'expo-image';
import * as Notifications from 'expo-notifications';
import { DarkTheme, DefaultTheme, Stack, ThemeProvider, useRouter } from 'expo-router';
import * as SplashScreen from 'expo-splash-screen';
import { StatusBar } from 'expo-status-bar';
import React, { useEffect } from 'react';
import { Platform, View } from 'react-native';
import { GestureHandlerRootView } from 'react-native-gesture-handler';
import { KeyboardProvider } from 'react-native-keyboard-controller';
import { SafeAreaProvider } from 'react-native-safe-area-context';

import { AuthGate } from '@/components/auth-gate';
import { BridgeLoader } from '@/components/bridge-loader';
import { ComposerBubbleMenuProvider } from '@/components/composer-bubble-menu';
import { QuickRefSheet } from '@/components/quick-ref-sheet';
import { RunInspectorModal } from '@/components/run-inspector-modal';
import { SelectTextProvider } from '@/components/select-text-modal';
import { ToastHost } from '@/components/toast-host';
import { WhatsNewModal } from '@/components/whats-new-modal';
import {
  configureForegroundNotificationHandler,
  resolveNotificationDeepLink,
} from '@/lib/notifications';
import { BridgeStoreProvider, useBridgeStore } from '@/state/bridge-store';
import { AppThemeProvider, useAppTheme } from '@/theme';

const BRIDGE_EMBLEM = require('@/assets/images/bridge.png');

void SplashScreen.preventAutoHideAsync().catch(() => {});
configureForegroundNotificationHandler();

function AppNavigator() {
  const { colors, mode } = useAppTheme();
  const router = useRouter();
  const { authPhase, activeProjectSlug, selectProject, setActiveChannel } = useBridgeStore();

  useEffect(() => {
    if (authPhase !== 'authenticated' || Platform.OS === 'web') return undefined;

    const handleNotificationTap = (data: Record<string, unknown> | undefined) => {
      const target = resolveNotificationDeepLink(data);
      if (!target) return;
      const navigate = () => {
        if (target.channel) {
          setActiveChannel(target.channel);
        }
        router.push(target.pathname as never);
      };
      if (target.projectSlug && target.projectSlug !== activeProjectSlug) {
        void selectProject(target.projectSlug).finally(navigate);
      } else {
        navigate();
      }
    };

    void Notifications.getLastNotificationResponseAsync()
      .then((res) => {
        if (res?.notification?.request?.content?.data) {
          handleNotificationTap(
            res.notification.request.content.data as Record<string, unknown>,
          );
        }
      })
      .catch(() => {});

    const sub = Notifications.addNotificationResponseReceivedListener((res) => {
      handleNotificationTap(
        res.notification.request.content.data as Record<string, unknown> | undefined,
      );
    });
    return () => sub.remove();
  }, [activeProjectSlug, authPhase, router, selectProject, setActiveChannel]);

  useEffect(() => {
    if (authPhase !== 'checking') {
      void SplashScreen.hideAsync().catch(() => {});
    }
  }, [authPhase]);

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
            backgroundColor: colors.canvas,
            alignItems: 'center',
            justifyContent: 'center',
            gap: 16,
          }}
        >
          <Image
            source={BRIDGE_EMBLEM}
            style={{ width: 56, height: 56, borderRadius: 14 }}
            contentFit="cover"
          />
          <BridgeLoader size="md" accessibilityLabel="Connecting to Bridge" />
        </View>
      ) : authPhase === 'unauthenticated' ? (
        <AuthGate />
      ) : (
        <View style={{ flex: 1, backgroundColor: colors.canvas }}>
          <Stack
            screenOptions={{
              headerShown: false,
              contentStyle: { backgroundColor: colors.canvas },
            }}
          >
            <Stack.Screen name="(tabs)" />
            <Stack.Screen name="thread/[id]" />
            <Stack.Screen
              name="new-thread"
              options={{ presentation: 'modal' }}
            />
            <Stack.Screen
              name="item/[id]"
              options={{ presentation: 'modal' }}
            />
            <Stack.Screen
              name="hub"
              options={{ presentation: 'modal' }}
            />
          </Stack>
          <QuickRefSheet />
          <RunInspectorModal />
          <WhatsNewModal />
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
              <ComposerBubbleMenuProvider>
                <SelectTextProvider>
                  <AppNavigator />
                </SelectTextProvider>
              </ComposerBubbleMenuProvider>
            </BridgeStoreProvider>
          </AppThemeProvider>
        </SafeAreaProvider>
      </KeyboardProvider>
    </GestureHandlerRootView>
  );
}
