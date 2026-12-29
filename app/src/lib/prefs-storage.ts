import * as SecureStore from 'expo-secure-store';

import type { DraftStorage } from '@/lib/prefs-storage-drafts';

function toSafeKey(key: string): string {
  return key.replace(/[^a-zA-Z0-9._-]/g, '_');
}

export async function readPref(key: string): Promise<string | null> {
  try {
    return await SecureStore.getItemAsync(toSafeKey(key));
  } catch {
    return null;
  }
}

export async function writePref(key: string, value: string): Promise<void> {
  try {
    await SecureStore.setItemAsync(toSafeKey(key), value);
  } catch {
    // Ignore non-fatal preference write failure
  }
}

/** Native drafts last while the app runs: SecureStore is asynchronous and too small for them. */
export const draftStorage: DraftStorage | null = null;
