import React, { createContext, useContext } from 'react';
import { Platform, useWindowDimensions, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { computeTabBarBottomInset } from '@/lib/flows-helpers';
import { DESKTOP_BREAKPOINT, useAppTheme } from '@/theme';

import { TopBar } from './top-bar';

export { computeTabBarBottomInset };

/**
 * Systemic bottom clearance (in logical points) required so scrollable content inside
 * any `<TabScreenFrame>` screen scrolls cleanly above the platform's bottom navigation bar
 * (including iOS 26 `NativeTabs` floating Liquid Glass pill).
 */
export const TabBarInsetContext = createContext<number>(0);

export function useTabBarBottomInset(): number {
  return useContext(TabBarInsetContext);
}

/**
 * Wraps each tab screen: renders `<TopBar />` on native iOS/Android while letting
 * `(tabs)/_layout.web.tsx` render the adaptive mobile TopBar / desktop Left Rail on Web,
 * and provides `TabBarInsetContext` so `<BridgeRefreshScrollView>` and custom canvases
 * automatically clear the bottom tab bar on every platform.
 */
export function TabScreenFrame({
  children,
  showChatSearch = false,
}: {
  children: React.ReactNode;
  showChatSearch?: boolean;
}) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;
  const tabBarBottomInset = computeTabBarBottomInset(Platform.OS, insets.bottom, isDesktop);

  return (
    <TabBarInsetContext.Provider value={tabBarBottomInset}>
      <View style={{ flex: 1, backgroundColor: colors.canvas }}>
        {Platform.OS !== 'web' ? <TopBar showChatSearch={showChatSearch} /> : null}
        <View style={{ flex: 1, minWidth: 0 }}>{children}</View>
      </View>
    </TabBarInsetContext.Provider>
  );
}
