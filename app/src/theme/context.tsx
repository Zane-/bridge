import React, { createContext, useCallback, useContext, useEffect, useMemo, useState } from 'react';
import { Platform } from 'react-native';

import { readPref, writePref } from '@/lib/prefs-storage';

import { type BridgePalette, getPalette, type ThemeMode } from './colors';

interface ThemeContextValue {
  mode: ThemeMode;
  colors: BridgePalette;
  setMode: (mode: ThemeMode) => void;
  toggleMode: () => void;
}

const ThemeContext = createContext<ThemeContextValue>({
  mode: 'dark',
  colors: getPalette('dark'),
  setMode: () => {},
  toggleMode: () => {},
});

const THEME_PREF_KEY = 'bridge.theme';

export function AppThemeProvider({ children }: { children: React.ReactNode }) {
  const [mode, setModeState] = useState<ThemeMode>('dark');

  useEffect(() => {
    let active = true;
    void readPref(THEME_PREF_KEY).then((saved) => {
      if (!active) return;
      if (saved === 'light' || saved === 'dark') {
        setModeState(saved);
      }
    });
    return () => {
      active = false;
    };
  }, []);

  const colors = useMemo(() => getPalette(mode), [mode]);

  useEffect(() => {
    if (Platform.OS === 'web' && typeof document !== 'undefined') {
      document.documentElement.style.colorScheme = mode;
      document.documentElement.style.backgroundColor = colors.canvas;
      document.body.style.backgroundColor = colors.canvas;
      document.body.style.color = colors.text;
      const themeMeta = document.querySelector('meta[name="theme-color"]');
      if (themeMeta) {
        themeMeta.setAttribute('content', colors.canvas);
      }
    }
  }, [mode, colors]);

  const setMode = useCallback((next: ThemeMode) => {
    setModeState(next);
    void writePref(THEME_PREF_KEY, next);
  }, []);

  const toggleMode = useCallback(() => {
    setModeState((prev) => {
      const next: ThemeMode = prev === 'dark' ? 'light' : 'dark';
      void writePref(THEME_PREF_KEY, next);
      return next;
    });
  }, []);

  const value = useMemo(
    () => ({ mode, colors, setMode, toggleMode }),
    [mode, colors, setMode, toggleMode],
  );

  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}

export function useAppTheme(): ThemeContextValue {
  return useContext(ThemeContext);
}
