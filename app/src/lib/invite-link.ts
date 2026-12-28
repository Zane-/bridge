import { Platform } from 'react-native';

import type { MemberRole } from '@/types/bridge';

/** The code sits in the URL fragment, which browsers never send to the server. */
const CODE_PATTERN = /bri_[0-9a-f]{48}/i;

/** Accepts a bare code or a whole invite link. */
export function extractInviteCode(input: string): string {
  return CODE_PATTERN.exec(input)?.[0] ?? input.trim();
}

/** The code from the link that opened the web app, read once before anything rewrites the URL. */
export const launchInviteCode: string | null =
  Platform.OS === 'web' && typeof window !== 'undefined'
    ? (CODE_PATTERN.exec(window.location.hash)?.[0] ?? null)
    : null;

export function clearLaunchInvite(): void {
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

export const ROLE_LABELS: Record<MemberRole, string> = {
  viewer: 'Viewer',
  contributor: 'Contributor',
  admin: 'Admin',
};

export const ROLE_SUMMARIES: Record<MemberRole, string> = {
  viewer: 'Can read the project: tasks, reviews, chat and files.',
  contributor: 'Can also chat, create and claim tasks, review, and bring their own agents.',
  admin: 'The same access as a contributor today.',
};
