import React, { useEffect, useMemo, useState } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
} from 'react-native';
import { BridgeTextInput } from '@/components/bridge-text-input';

import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { type DropdownOption, SearchableDropdown } from '@/components/searchable-dropdown';
import { formatStatusLabel, PRIORITY_ORDER } from '@/lib/format';
import {
  clearTaskDraft,
  EMPTY_TASK_DRAFT,
  openTaskDraft,
  saveTaskDraft,
  type TaskDraft,
  taskDraftKey,
} from '@/lib/task-draft';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { ItemKind, Priority, WorkItem } from '@/types/bridge';

const KINDS: ItemKind[] = ['task', 'bug', 'design', 'discussion'];
const PRIORITIES: Priority[] = ['P0', 'P1', 'P2', 'P3'];

export function CreateTaskModal({
  visible,
  initialParentId,
  initialMilestoneId,
  onClose,
  onCreated,
}: {
  visible: boolean;
  initialParentId?: string | null;
  initialMilestoneId?: string | null;
  onClose: () => void;
  onCreated?: (item: WorkItem) => void;
}) {
  const { colors } = useAppTheme();
  const { items, milestones, caller, activeProjectSlug, createItem, showToast } = useBridgeStore();

  // Fixed while the form is open, so a project switch behind it cannot swap the text out.
  const [draftKey, setDraftKey] = useState('');
  const [draft, setDraft] = useState<TaskDraft>(EMPTY_TASK_DRAFT);
  const { title, kind, priority, parentId, milestoneId, description, acLines } = draft;
  const [openDropdown, setOpenDropdown] = useState<'milestone' | 'parent' | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const updateDraft = (patch: Partial<TaskDraft>) => {
    const next = { ...draft, ...patch };
    setDraft(next);
    saveTaskDraft(draftKey, next);
  };

  useEffect(() => {
    if (!visible) return;
    const key = taskDraftKey(caller?.agent_id, activeProjectSlug, initialParentId);
    setDraftKey(key);
    setDraft(
      openTaskDraft(key, {
        parentId: initialParentId,
        milestoneId: initialMilestoneId,
        parentExists: (id) => items.some((i) => i.id === id),
        milestoneExists: (id) =>
          milestones.some((m) => m.id === id && m.status !== 'archived'),
      }),
    );
    setOpenDropdown(null);
    // Only opening loads the draft. Live hub updates must not reset a form in use.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visible, initialParentId, initialMilestoneId]);

  const eligibleMilestones = useMemo(
    () =>
      milestones.filter(
        (m) =>
          (!activeProjectSlug || m.project_slug === activeProjectSlug) &&
          m.status !== 'archived',
      ),
    [milestones, activeProjectSlug],
  );

  const eligibleParents = useMemo(
    () =>
      items
        .filter(
          (i) =>
            (!activeProjectSlug || i.project_slug === activeProjectSlug) &&
            !i.parent_id &&
            !i.external_readonly &&
            ((i.status !== 'merged' && i.status !== 'closed') || i.id === parentId),
        )
        .sort((a, b) => {
          const pa = PRIORITY_ORDER[a.priority] ?? 9;
          const pb = PRIORITY_ORDER[b.priority] ?? 9;
          if (pa !== pb) return pa - pb;
          return b.updated_at.localeCompare(a.updated_at);
        }),
    [items, activeProjectSlug, parentId],
  );

  const milestoneOptions = useMemo<DropdownOption[]>(
    () => [
      { value: null, label: 'Unscheduled', subtitle: 'Not assigned to a milestone' },
      ...eligibleMilestones.map((m) => ({
        value: m.id,
        label: m.title,
        subtitle:
          m.counts.total > 0
            ? `${m.counts.done}/${m.counts.total} shipped`
            : m.target_date
              ? `Target ${m.target_date}`
              : undefined,
        badge: {
          label: m.status === 'active' ? 'Active' : m.status === 'completed' ? 'Done' : 'Planned',
          tone:
            m.status === 'active'
              ? ('accent' as const)
              : m.status === 'completed'
                ? ('success' as const)
                : ('neutral' as const),
        },
      })),
    ],
    [eligibleMilestones],
  );

  const parentOptions = useMemo<DropdownOption[]>(
    () => [
      { value: null, label: 'None (top-level)', subtitle: 'Standalone work item' },
      ...eligibleParents.map((p) => ({
        value: p.id,
        label: p.title,
        subtitle: `${p.kind} · ${formatStatusLabel(p.status)}`,
        badge: {
          label: p.priority,
          tone:
            p.priority === 'P0'
              ? ('danger' as const)
              : p.priority === 'P1'
                ? ('warning' as const)
                : ('muted' as const),
        },
      })),
    ],
    [eligibleParents],
  );

  const handleCreate = async () => {
    const trimmedTitle = title.trim();
    if (!trimmedTitle || submitting) return;
    setSubmitting(true);
    try {
      const acceptance_criteria = acLines
        .split('\n')
        .map((line) => line.replace(/^[-*•\[\]\sxX]+/, '').trim())
        .filter(Boolean)
        .map((text) => ({ text, done: false }));
      const created = await createItem({
        title: trimmedTitle,
        kind,
        priority,
        description: description.trim(),
        parent_id: parentId ?? undefined,
        milestone_id: milestoneId ?? undefined,
        acceptance_criteria,
      });
      clearTaskDraft(draftKey);
      onClose();
      onCreated?.(created);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to create task', 'danger');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Modal visible={visible} animationType="slide" transparent onRequestClose={onClose}>
      <KeyboardAvoidingView
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        style={{
          flex: 1,
          backgroundColor: 'rgba(0,0,0,0.55)',
          justifyContent: 'center',
          alignItems: 'center',
          padding: spacing.lg,
        }}
      >
        <View
          style={{
            width: '100%',
            maxWidth: 560,
            maxHeight: '90%',
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            overflow: 'hidden',
          }}
        >
          {/* Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.md,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
            }}
          >
            <Text style={[typography.headline, { color: colors.text }]}>
              {initialParentId ? 'New Subtask' : 'New Task'}
            </Text>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close"
              onPress={onClose}
              style={{
                width: 34,
                height: 34,
                alignItems: 'center',
                justifyContent: 'center',
                borderRadius: radius.sm,
              }}
            >
              <Icon name="close" size={18} color={colors.textMuted} />
            </Pressable>
          </View>

          <ScrollView
            nestedScrollEnabled
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
          >
            {/* Title */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                TITLE
              </Text>
              <BridgeTextInput
                value={title}
                onChangeText={(title) => updateDraft({ title })}
                placeholder="e.g. Implement sandboxed HTML mockup viewer"
                placeholderTextColor={colors.textMuted}
                autoFocus
                style={{
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 10,
                  fontSize: 15,
                }}
              />
            </View>

            {/* Kind & Priority */}
            <View style={{ flexDirection: 'row', gap: spacing.lg, flexWrap: 'wrap' }}>
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  KIND
                </Text>
                <View style={{ flexDirection: 'row', gap: 6, flexWrap: 'wrap' }}>
                  {KINDS.map((k) => {
                    const active = k === kind;
                    return (
                      <Pressable
                        key={k}
                        onPress={() => updateDraft({ kind: k })}
                        style={{
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : colors.border,
                        }}
                      >
                        <Text
                          style={[
                            typography.caption,
                            {
                              color: active ? colors.accent : colors.textSecondary,
                              fontWeight: '600',
                            },
                          ]}
                        >
                          {k}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
              </View>

              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  PRIORITY
                </Text>
                <View style={{ flexDirection: 'row', gap: 6 }}>
                  {PRIORITIES.map((p) => {
                    const active = p === priority;
                    return (
                      <Pressable
                        key={p}
                        onPress={() => updateDraft({ priority: p })}
                        style={{
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : colors.border,
                        }}
                      >
                        <Text
                          style={[
                            typography.mono,
                            {
                              fontSize: 12,
                              color: active ? colors.accent : colors.textSecondary,
                              fontWeight: '700',
                            },
                          ]}
                        >
                          {p}
                        </Text>
                      </Pressable>
                    );
                  })}
                </View>
              </View>
            </View>

            {/* Optional Milestone */}
            {eligibleMilestones.length > 0 ? (
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  MILESTONE (OPTIONAL)
                </Text>
                <SearchableDropdown
                  options={milestoneOptions}
                  value={milestoneId}
                  onChange={(milestoneId) => updateDraft({ milestoneId })}
                  placeholder="Unscheduled"
                  searchPlaceholder="Search milestones…"
                  accessibilityLabel="Select milestone"
                  open={openDropdown === 'milestone'}
                  onToggleOpen={() =>
                    setOpenDropdown((prev) => (prev === 'milestone' ? null : 'milestone'))
                  }
                />
              </View>
            ) : null}

            {/* Optional Parent Task (1-level hierarchy) */}
            {eligibleParents.length > 0 ? (
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  PARENT TASK (OPTIONAL · 1-LEVEL MAX)
                </Text>
                <SearchableDropdown
                  options={parentOptions}
                  value={parentId}
                  onChange={(parentId) => updateDraft({ parentId })}
                  placeholder="None (top-level)"
                  searchPlaceholder="Search parent tasks…"
                  accessibilityLabel="Select parent task"
                  open={openDropdown === 'parent'}
                  onToggleOpen={() =>
                    setOpenDropdown((prev) => (prev === 'parent' ? null : 'parent'))
                  }
                />
              </View>
            ) : null}

            {/* Description */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                DESCRIPTION (MARKDOWN)
              </Text>
              <BridgeTextInput
                value={description}
                onChangeText={(description) => updateDraft({ description })}
                placeholder="Scope, goals, links, or constraints…"
                placeholderTextColor={colors.textMuted}
                multiline
                style={{
                  minHeight: 80,
                  maxHeight: 160,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 10,
                  fontSize: 14,
                  textAlignVertical: 'top',
                }}
              />
            </View>

            {/* Initial Acceptance Criteria */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                ACCEPTANCE CRITERIA (ONE PER LINE)
              </Text>
              <BridgeTextInput
                value={acLines}
                onChangeText={(acLines) => updateDraft({ acLines })}
                placeholder={'Unit tests pass with zero clippy warnings\nWeb & iOS UI renders cleanly'}
                placeholderTextColor={colors.textMuted}
                multiline
                style={{
                  minHeight: 72,
                  maxHeight: 150,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 10,
                  fontSize: 13,
                  textAlignVertical: 'top',
                }}
              />
            </View>
          </ScrollView>

          {/* Footer */}
          <View
            style={{
              flexDirection: 'row',
              justifyContent: 'flex-end',
              gap: spacing.sm,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.md,
              borderTopWidth: 1,
              borderBottomColor: colors.border,
              borderTopColor: colors.border,
            }}
          >
            <Pressable
              accessibilityRole="button"
              onPress={onClose}
              style={{
                minHeight: MIN_TOUCH_TARGET - 4,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                borderWidth: 1,
                borderColor: colors.border,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Text style={[typography.subhead, { color: colors.textSecondary }]}>Cancel</Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={submitting || !title.trim()}
              onPress={() => void handleCreate()}
              style={({ pressed }) => ({
                minHeight: MIN_TOUCH_TARGET - 4,
                paddingHorizontal: spacing.lg,
                borderRadius: radius.md,
                backgroundColor: colors.accent,
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                opacity: submitting || !title.trim() ? 0.45 : pressed ? 0.8 : 1,
              })}
            >
              {submitting ? <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Creating task" /> : null}
              <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
                {initialParentId ? 'Create Subtask' : 'Create Task'}
              </Text>
            </Pressable>
          </View>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
