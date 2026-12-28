import React, { createContext, useCallback, useContext, useEffect, useMemo, useState } from 'react';
import { Appearance, Platform, useColorScheme } from 'react-native';

import { readPref, writePref } from '@/lib/prefs-storage';

import { type BridgePalette, getPalette, type ThemeMode, type ThemePreference } from './colors';

interface ThemeContextValue {
  /** Resolved active palette mode (`'dark' | 'light'`). */
  mode: ThemeMode;
  /** User-selected theme preference (`'light' | 'dark' | 'system'`). */
  preference: ThemePreference;
  colors: BridgePalette;
  setPreference: (pref: ThemePreference) => void;
  setMode: (mode: ThemeMode) => void;
  toggleMode: () => void;
}

const ThemeContext = createContext<ThemeContextValue>({
  mode: 'dark',
  preference: 'dark',
  colors: getPalette('dark'),
  setPreference: () => {},
  setMode: () => {},
  toggleMode: () => {},
});

const THEME_PREF_KEY = 'bridge.theme';

export function AppThemeProvider({ children }: { children: React.ReactNode }) {
  const systemScheme = useColorScheme();
  const [preference, setPreferenceState] = useState<ThemePreference>('dark');

  useEffect(() => {
    let active = true;
    void readPref(THEME_PREF_KEY).then((saved) => {
      if (!active) return;
      if (saved === 'light' || saved === 'dark' || saved === 'system') {
        setPreferenceState(saved);
      }
    });
    return () => {
      active = false;
    };
  }, []);

  const mode: ThemeMode =
    preference === 'system' ? (systemScheme === 'light' ? 'light' : 'dark') : preference;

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
    } else if (typeof Appearance.setColorScheme === 'function') {
      // Sync native UIKit/Android appearance with explicit Light/Dark choice (or 'auto' for System)
      // so native controls, keyboards, sheets, and switches match the active Bridge palette.
      Appearance.setColorScheme(preference === 'system' ? 'auto' : preference);
    }
  }, [mode, preference, colors]);

  const setPreference = useCallback((next: ThemePreference) => {
    setPreferenceState(next);
    void writePref(THEME_PREF_KEY, next);
  }, []);

  const setMode = useCallback(
    (next: ThemeMode) => {
      setPreference(next);
    },
    [setPreference],
  );

  const toggleMode = useCallback(() => {
    const next: ThemeMode = mode === 'dark' ? 'light' : 'dark';
    setPreference(next);
  }, [mode, setPreference]);

  const value = useMemo(
    () => ({ mode, preference, colors, setPreference, setMode, toggleMode }),
    [mode, preference, colors, setPreference, setMode, toggleMode],
  );

  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}

export function useAppTheme(): ThemeContextValue {
  return useContext(ThemeContext);
}
