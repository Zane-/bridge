import React from 'react';
import { Platform, View } from 'react-native';

import { useAppTheme } from '@/theme';

import { TopBar } from './top-bar';

/**
 * Wraps each tab screen: renders `<TopBar />` on native iOS/Android while letting
 * `(tabs)/_layout.web.tsx` render the adaptive mobile TopBar / desktop Left Rail on Web.
 */
export function TabScreenFrame({
  children,
  showChatSearch = false,
}: {
  children: React.ReactNode;
  showChatSearch?: boolean;
}) {
  const { colors } = useAppTheme();
  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {Platform.OS !== 'web' ? <TopBar showChatSearch={showChatSearch} /> : null}
      <View style={{ flex: 1, minWidth: 0 }}>{children}</View>
    </View>
  );
}
