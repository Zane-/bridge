import type { DraftStorage } from '@/lib/prefs-storage-drafts';

export async function readPref(key: string): Promise<string | null> {
  try {
    if (typeof window !== 'undefined' && window.localStorage) {
      return window.localStorage.getItem(key);
    }
  } catch {
    // Restricted storage environment
  }
  return null;
}

export async function writePref(key: string, value: string): Promise<void> {
  try {
    if (typeof window !== 'undefined' && window.localStorage) {
      window.localStorage.setItem(key, value);
    }
  } catch {
    // Restricted storage environment
  }
}

export const draftStorage: DraftStorage | null = {
  read: (key) => {
    try {
      return window.localStorage.getItem(key);
    } catch {
      return null; // Restricted storage environment
    }
  },
  write: (key, value) => {
    try {
      if (value === null) {
        window.localStorage.removeItem(key);
      } else {
        window.localStorage.setItem(key, value);
      }
    } catch {
      // Storage blocked or full: the draft still lives in memory until reload
    }
  },
  keys: () => {
    try {
      return Object.keys(window.localStorage);
    } catch {
      return [];
    }
  },
  onExternalChange: (listener) => {
    if (typeof window === 'undefined') return;
    window.addEventListener('storage', (e) => {
      if (e.key !== null) listener(e.key, e.newValue);
    });
  },
};
