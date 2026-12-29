import assert from 'node:assert/strict';
import test from 'node:test';

import {
  clearTaskDraft,
  EMPTY_TASK_DRAFT,
  openTaskDraft,
  saveTaskDraft,
  taskDraftKey,
} from '../app/src/lib/task-draft.ts';

const known = { parentExists: () => true, milestoneExists: () => true };
const typed = {
  ...EMPTY_TASK_DRAFT,
  title: 'Fix login',
  kind: 'bug' as const,
  priority: 'P1' as const,
  milestoneId: 'm1',
  description: 'Steps to reproduce',
  acLines: 'It works',
};

test('reopening restores every field until the task is created', () => {
  const key = taskDraftKey('owner', 'restore', null);
  saveTaskDraft(key, typed);
  assert.deepEqual(openTaskDraft(key, known), typed);
  clearTaskDraft(key);
  assert.deepEqual(openTaskDraft(key, known), EMPTY_TASK_DRAFT);
});

test('drafts do not cross people, projects or parents', () => {
  saveTaskDraft(taskDraftKey('owner', 'a', null), typed);
  for (const other of [
    taskDraftKey('someone-else', 'a', null),
    taskDraftKey('owner', 'b', null),
    taskDraftKey('owner', 'a', 'parent-1'),
  ]) {
    assert.equal(openTaskDraft(other, known).title, '');
  }
});

test('the milestone or parent the form was opened from wins, and the text stays', () => {
  const key = taskDraftKey('owner', 'context', null);
  saveTaskDraft(key, typed);
  const opened = openTaskDraft(key, { ...known, milestoneId: 'm2', parentId: 'p2' });
  assert.equal(opened.milestoneId, 'm2');
  assert.equal(opened.parentId, 'p2');
  assert.equal(opened.title, typed.title);
});

test('a removed parent or milestone is dropped from the draft', () => {
  const key = taskDraftKey('owner', 'removed', null);
  saveTaskDraft(key, { ...typed, parentId: 'p1' });
  const opened = openTaskDraft(key, { parentExists: () => false, milestoneExists: () => false });
  assert.equal(opened.parentId, null);
  assert.equal(opened.milestoneId, null);
  assert.equal(opened.title, typed.title);
});

test('a form with no typed text leaves no draft behind', () => {
  const key = taskDraftKey('owner', 'blank', null);
  saveTaskDraft(key, typed);
  saveTaskDraft(key, { ...EMPTY_TASK_DRAFT, title: '  ', milestoneId: 'm1' });
  assert.deepEqual(openTaskDraft(key, known), EMPTY_TASK_DRAFT);
});
