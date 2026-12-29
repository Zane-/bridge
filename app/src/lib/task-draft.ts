import type { ItemKind, Priority } from '@/types/bridge';

/** Everything the Create Task form holds before it is submitted. */
export interface TaskDraft {
  title: string;
  kind: ItemKind;
  priority: Priority;
  parentId: string | null;
  milestoneId: string | null;
  description: string;
  acLines: string;
}

export const EMPTY_TASK_DRAFT: TaskDraft = {
  title: '',
  kind: 'task',
  priority: 'P2',
  parentId: null,
  milestoneId: null,
  description: '',
  acLines: '',
};

// Held in memory: a draft outlives the modal and the screen that opened it, not a reload.
const drafts = new Map<string, TaskDraft>();

/** One draft per person and project, with a separate one for each parent's subtask form. */
export function taskDraftKey(
  callerId: string | null | undefined,
  projectSlug: string,
  parentId: string | null | undefined,
): string {
  return JSON.stringify([callerId ?? '', projectSlug, parentId ?? '']);
}

/** Keeps the draft while it has typed text. An untouched form leaves nothing behind. */
export function saveTaskDraft(key: string, draft: TaskDraft): void {
  if (draft.title.trim() || draft.description.trim() || draft.acLines.trim()) {
    drafts.set(key, draft);
  } else {
    drafts.delete(key);
  }
}

export function clearTaskDraft(key: string): void {
  drafts.delete(key);
}

/**
 * The form's contents when it opens: the kept draft, or an empty form. A parent or milestone
 * the form was opened from wins over the draft's, and links to things since removed are dropped.
 */
export function openTaskDraft(
  key: string,
  context: {
    parentId?: string | null;
    milestoneId?: string | null;
    parentExists: (id: string) => boolean;
    milestoneExists: (id: string) => boolean;
  },
): TaskDraft {
  const kept = drafts.get(key) ?? EMPTY_TASK_DRAFT;
  const keptParent = kept.parentId && context.parentExists(kept.parentId) ? kept.parentId : null;
  const keptMilestone =
    kept.milestoneId && context.milestoneExists(kept.milestoneId) ? kept.milestoneId : null;
  return {
    ...kept,
    parentId: context.parentId ?? keptParent,
    milestoneId: context.milestoneId ?? keptMilestone,
  };
}
