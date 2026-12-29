import { draftStorage } from '@/lib/prefs-storage';
import { createDraftStore } from '@/lib/prefs-storage-drafts';

/** Every unsent chat, thread and item draft on this device. */
export const composerDrafts = createDraftStore(draftStorage);
