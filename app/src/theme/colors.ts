export type ThemeMode = 'dark' | 'light';
export type ThemePreference = 'light' | 'dark' | 'system';

export interface BridgePalette {
  mode: ThemeMode;
  canvas: string;
  surface: string;
  surfaceRaised: string;
  surfaceMuted: string;
  border: string;
  borderSubtle: string;
  text: string;
  textSecondary: string;
  textMuted: string;
  /** Single primary brand accent (electric sky-cyan) */
  accent: string;
  accentSoft: string;
  accentBorder: string;
  onAccent: string;
  /** Semantic status colors — strictly reserved for status & outcomes */
  success: string;
  successSoft: string;
  successBorder: string;
  warning: string;
  warningSoft: string;
  warningBorder: string;
  danger: string;
  dangerSoft: string;
  dangerBorder: string;
  /** Neutral chip surface */
  neutralSoft: string;
  neutralBorder: string;
  /** Subtle verified-human (admin) highlight */
  humanSoft: string;
  humanBorder: string;
  /** Code surface */
  codeBg: string;
  /** High-contrast switch track color in the off state (always set via ios_backgroundColor too) */
  switchTrackOff: string;
  overlay: string;
  tabBarBg: string;
  shadowCard: string;
}

export const darkPalette: BridgePalette = {
  mode: 'dark',
  canvas: '#0b0f19',
  surface: '#111827',
  surfaceRaised: '#172033',
  surfaceMuted: '#0f1626',
  border: '#1e293b',
  borderSubtle: 'rgba(148, 163, 184, 0.14)',
  text: '#f8fafc',
  textSecondary: '#cbd5e1',
  textMuted: '#8899b0',
  accent: '#38bdf8',
  accentSoft: 'rgba(56, 189, 248, 0.13)',
  accentBorder: 'rgba(56, 189, 248, 0.34)',
  onAccent: '#061523',
  success: '#22c55e',
  successSoft: 'rgba(34, 197, 94, 0.14)',
  successBorder: 'rgba(34, 197, 94, 0.32)',
  warning: '#f59e0b',
  warningSoft: 'rgba(245, 158, 11, 0.14)',
  warningBorder: 'rgba(245, 158, 11, 0.34)',
  // Readable as text on every dark surface and tint. Labels on a danger fill use onAccent.
  danger: '#fe929f',
  dangerSoft: 'rgba(244, 63, 94, 0.14)',
  dangerBorder: 'rgba(244, 63, 94, 0.34)',
  neutralSoft: 'rgba(148, 163, 184, 0.10)',
  neutralBorder: 'rgba(148, 163, 184, 0.22)',
  humanSoft: 'rgba(56, 189, 248, 0.08)',
  humanBorder: 'rgba(56, 189, 248, 0.28)',
  codeBg: '#090d16',
  switchTrackOff: '#334155',
  overlay: 'rgba(2, 6, 23, 0.72)',
  tabBarBg: 'rgba(11, 15, 25, 0.96)',
  shadowCard: '0 2px 10px rgba(0, 0, 0, 0.28)',
};

export const lightPalette: BridgePalette = {
  mode: 'light',
  canvas: '#f4f6fa',
  surface: '#ffffff',
  surfaceRaised: '#f8fafc',
  surfaceMuted: '#eef2f7',
  border: '#dbe2ec',
  borderSubtle: 'rgba(15, 23, 42, 0.09)',
  text: '#0f172a',
  textSecondary: '#334155',
  // Text and status colors read at 4.5:1 or better on every light surface, on any tint, and on a
  // tint inside another tint (a badge in a highlighted row).
  // app/tests/theme-contrast.test.mjs checks this.
  textMuted: '#4b5a70',
  accent: '#075985',
  accentSoft: 'rgba(2, 132, 199, 0.10)',
  accentBorder: 'rgba(2, 132, 199, 0.30)',
  onAccent: '#ffffff',
  success: '#166534',
  successSoft: 'rgba(22, 163, 74, 0.11)',
  successBorder: 'rgba(22, 163, 74, 0.28)',
  warning: '#92400e',
  warningSoft: 'rgba(217, 119, 6, 0.12)',
  warningBorder: 'rgba(217, 119, 6, 0.30)',
  danger: '#9f1239',
  dangerSoft: 'rgba(225, 29, 72, 0.10)',
  dangerBorder: 'rgba(225, 29, 72, 0.28)',
  neutralSoft: 'rgba(15, 23, 42, 0.05)',
  neutralBorder: 'rgba(15, 23, 42, 0.12)',
  humanSoft: 'rgba(2, 132, 199, 0.07)',
  humanBorder: 'rgba(2, 132, 199, 0.24)',
  codeBg: '#f1f5f9',
  switchTrackOff: '#b8c4d4',
  overlay: 'rgba(15, 23, 42, 0.45)',
  tabBarBg: 'rgba(255, 255, 255, 0.96)',
  shadowCard: '0 1px 4px rgba(15, 23, 42, 0.06)',
};

export function getPalette(mode: ThemeMode): BridgePalette {
  return mode === 'light' ? lightPalette : darkPalette;
}
