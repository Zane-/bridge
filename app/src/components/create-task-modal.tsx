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
  const { items, milestones, activeProjectSlug, createItem, showToast } = useBridgeStore();

  const [title, setTitle] = useState('');
  const [kind, setKind] = useState<ItemKind>('task');
  const [priority, setPriority] = useState<Priority>('P2');
  const [parentId, setParentId] = useState<string | null>(initialParentId ?? null);
  const [milestoneId, setMilestoneId] = useState<string | null>(initialMilestoneId ?? null);
  const [description, setDescription] = useState('');
  const [acLines, setAcLines] = useState('');
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (visible) {
      setTitle('');
      setKind('task');
      setPriority('P2');
      setParentId(initialParentId ?? null);
      setMilestoneId(initialMilestoneId ?? null);
      setDescription('');
      setAcLines('');
    }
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
      items.filter(
        (i) =>
          (!activeProjectSlug || i.project_slug === activeProjectSlug) &&
          !i.parent_id &&
          !i.external_readonly,
      ),
    [items, activeProjectSlug],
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
                onChangeText={setTitle}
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
                        onPress={() => setKind(k)}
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
                        onPress={() => setPriority(p)}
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
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator={false}
                  contentContainerStyle={{ gap: 6 }}
                >
                  <Pressable
                    onPress={() => setMilestoneId(null)}
                    style={{
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 6,
                      borderRadius: radius.sm,
                      backgroundColor: milestoneId === null ? colors.accentSoft : colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: milestoneId === null ? colors.accentBorder : colors.border,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        { color: milestoneId === null ? colors.accent : colors.textSecondary },
                      ]}
                    >
                      Unscheduled
                    </Text>
                  </Pressable>
                  {eligibleMilestones.map((m) => {
                    const selected = milestoneId === m.id;
                    return (
                      <Pressable
                        key={m.id}
                        onPress={() => setMilestoneId(m.id)}
                        style={{
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          maxWidth: 200,
                          backgroundColor: selected ? colors.accentSoft : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: selected ? colors.accentBorder : colors.border,
                        }}
                      >
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.caption,
                            { color: selected ? colors.accent : colors.textSecondary },
                          ]}
                        >
                          {m.title}
                        </Text>
                      </Pressable>
                    );
                  })}
                </ScrollView>
              </View>
            ) : null}

            {/* Optional Parent Task (1-level hierarchy) */}
            {eligibleParents.length > 0 ? (
              <View style={{ gap: 6 }}>
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  PARENT TASK (OPTIONAL · 1-LEVEL MAX)
                </Text>
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator={false}
                  contentContainerStyle={{ gap: 6 }}
                >
                  <Pressable
                    onPress={() => setParentId(null)}
                    style={{
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 6,
                      borderRadius: radius.sm,
                      backgroundColor: parentId === null ? colors.accentSoft : colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: parentId === null ? colors.accentBorder : colors.border,
                    }}
                  >
                    <Text
                      style={[
                        typography.caption,
                        { color: parentId === null ? colors.accent : colors.textSecondary },
                      ]}
                    >
                      None (top-level)
                    </Text>
                  </Pressable>
                  {eligibleParents.slice(0, 12).map((p) => {
                    const selected = parentId === p.id;
                    return (
                      <Pressable
                        key={p.id}
                        onPress={() => setParentId(p.id)}
                        style={{
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 6,
                          borderRadius: radius.sm,
                          maxWidth: 200,
                          backgroundColor: selected ? colors.accentSoft : colors.surfaceRaised,
                          borderWidth: 1,
                          borderColor: selected ? colors.accentBorder : colors.border,
                        }}
                      >
                        <Text
                          numberOfLines={1}
                          style={[
                            typography.caption,
                            { color: selected ? colors.accent : colors.textSecondary },
                          ]}
                        >
                          {p.title}
                        </Text>
                      </Pressable>
                    );
                  })}
                </ScrollView>
              </View>
            ) : null}

            {/* Description */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                DESCRIPTION (MARKDOWN)
              </Text>
              <BridgeTextInput
                value={description}
                onChangeText={setDescription}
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
                onChangeText={setAcLines}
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
