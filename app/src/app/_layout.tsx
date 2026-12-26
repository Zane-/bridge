import { Image } from 'expo-image';
import { DarkTheme, DefaultTheme, Stack, ThemeProvider } from 'expo-router';
import * as SplashScreen from 'expo-splash-screen';
import { StatusBar } from 'expo-status-bar';
import React, { useEffect } from 'react';
import { ActivityIndicator, View } from 'react-native';
import { GestureHandlerRootView } from 'react-native-gesture-handler';
import { SafeAreaProvider } from 'react-native-safe-area-context';

import { AuthGate } from '@/components/auth-gate';
import { QuickRefSheet } from '@/components/quick-ref-sheet';
import { ToastHost } from '@/components/toast-host';
import { WhatsNewModal } from '@/components/whats-new-modal';
import { BridgeStoreProvider, useBridgeStore } from '@/state/bridge-store';
import { AppThemeProvider, useAppTheme } from '@/theme';

const BRIDGE_EMBLEM = require('@/assets/images/bridge.png');

void SplashScreen.preventAutoHideAsync().catch(() => {});

function AppNavigator() {
  const { colors, mode } = useAppTheme();
  const { authPhase } = useBridgeStore();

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
          <ActivityIndicator color={colors.accent} />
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
      <SafeAreaProvider>
        <AppThemeProvider>
          <BridgeStoreProvider>
            <AppNavigator />
          </BridgeStoreProvider>
        </AppThemeProvider>
      </SafeAreaProvider>
    </GestureHandlerRootView>
  );
}
