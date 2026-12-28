import { Platform, type TextStyle } from 'react-native';

import type { MemberRole } from '@/types/bridge';

/** The code sits in the URL fragment, which browsers never send to the server. */
const CODE_PATTERN = /bri_[0-9a-f]{48}/i;

/** Accepts a bare code or a whole invite link. */
export function extractInviteCode(input: string): string {
  // Codes are issued in lowercase and matched exactly.
  return CODE_PATTERN.exec(input)?.[0].toLowerCase() ?? input.trim();
}

// Read once, before anything rewrites the URL.
let launchCode: string | null =
  Platform.OS === 'web' && typeof window !== 'undefined'
    ? (CODE_PATTERN.exec(window.location.hash)?.[0].toLowerCase() ?? null)
    : null;

/** The code from the link that opened the web app, until it has been used. */
export function launchInviteCode(): string | null {
  return launchCode;
}

export function clearLaunchInvite(): void {
  launchCode = null;
  if (Platform.OS !== 'web' || typeof window === 'undefined') return;
  if (!CODE_PATTERN.test(window.location.hash)) return;
  window.history.replaceState(null, '', window.location.pathname + window.location.search);
}

/** The address other people would open. On web that is wherever this page was served from. */
export function hubOrigin(serverUrl: string): string {
  if (serverUrl) return serverUrl.replace(/\/+$/, '');
  if (Platform.OS === 'web' && typeof window !== 'undefined') return window.location.origin;
  return '';
}

export function buildInviteLink(origin: string, code: string): string {
  return `${origin}/#invite=${code}`;
}

export function isLoopbackOrigin(origin: string): boolean {
  return /^https?:\/\/(localhost|127\.|\[::1\])/i.test(origin);
}

/**
 * Lets a token or invite link break mid-word, so it fits a phone screen. Native text already does;
 * on web an unbroken string would widen its row instead.
 */
export const WRAP_ANYWHERE = {
  minWidth: 0,
  ...(Platform.OS === 'web' ? { wordBreak: 'break-all' } : null),
} as TextStyle;

export const ROLE_LABELS: Record<MemberRole, string> = {
  viewer: 'Viewer',
  contributor: 'Contributor',
  admin: 'Admin',
};

export const ROLE_SUMMARIES: Record<MemberRole, string> = {
  viewer: 'Can read the project (tasks, reviews, chat and files), also with their own agents.',
  contributor: 'Can also chat, create and claim tasks, review, and bring their own agents.',
  admin: 'Can also approve this project\u2019s approval cards, including merges by the owner\u2019s agents.',
};
