/**
 * Half-filled approval and decision answers, held outside the card that shows them.
 *
 * Chat and thread lists unmount rows that scroll far enough out of view, so anything a card kept in
 * component state was lost on the way back. Drafts live in memory only: they last until the answer
 * is recorded, the request closes, or the app reloads.
 */
export interface ApprovalDraft {
  readonly note: string;
  readonly selectedLabels: readonly string[];
  readonly otherSelected: boolean;
  readonly otherText: string;
  readonly detailsExpanded: boolean;
  readonly toolScopeMode?: 'command' | 'toolchain';
  readonly toolCommandPrefix?: string;
}

export const EMPTY_APPROVAL_DRAFT: ApprovalDraft = {
  note: '',
  selectedLabels: [],
  otherSelected: false,
  otherText: '',
  detailsExpanded: false,
};

/** Oldest drafts are dropped past this, so a long session cannot grow without bound. */
export const MAX_APPROVAL_DRAFTS = 100;

const drafts = new Map<string, ApprovalDraft>();
const listeners = new Set<() => void>();

function notify() {
  for (const listener of [...listeners]) listener();
}

/** Drafts belong to the signed-in person, so the next one to sign in never sees them. */
export function approvalDraftKey(viewerId: string | null | undefined, approvalId: string): string {
  return `${(viewerId ?? '').toLowerCase()}\n${approvalId.toLowerCase()}`;
}

export function readApprovalDraft(key: string): ApprovalDraft {
  return drafts.get(key) ?? EMPTY_APPROVAL_DRAFT;
}

export function updateApprovalDraft(
  key: string,
  update: (draft: ApprovalDraft) => Partial<ApprovalDraft>,
): void {
  const current = readApprovalDraft(key);
  const next = { ...current, ...update(current) };
  // Re-insert so the most recently edited draft is the last to be dropped.
  drafts.delete(key);
  drafts.set(key, next);
  if (drafts.size > MAX_APPROVAL_DRAFTS) {
    const oldest = drafts.keys().next().value;
    if (oldest !== undefined) drafts.delete(oldest);
  }
  notify();
}

export function clearApprovalDraft(key: string): void {
  if (drafts.delete(key)) notify();
}

export function subscribeApprovalDrafts(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
