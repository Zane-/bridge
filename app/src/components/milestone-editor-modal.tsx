import React, { useEffect, useState } from 'react';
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
import { BridgeSwitch } from '@/components/bridge-switch';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { Milestone, MilestoneStatus } from '@/types/bridge';

const MILESTONE_STATUSES: { key: MilestoneStatus; label: string }[] = [
  { key: 'planned', label: 'Planned' },
  { key: 'active', label: 'Active' },
  { key: 'completed', label: 'Completed' },
  { key: 'archived', label: 'Archived' },
];

/** Mirrors server `validate_target_date` so invalid dates (e.g. 2026-02-30) fail before submit. */
function isValidCalendarDate(raw: string): boolean {
  const s = raw.trim();
  if (!/^\d{4}-\d{2}-\d{2}$/.test(s)) return false;
  const year = Number(s.slice(0, 4));
  const month = Number(s.slice(5, 7));
  const day = Number(s.slice(8, 10));
  if (year < 1970 || month < 1 || month > 12 || day < 1) return false;
  const leap = (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
  const daysInMonth = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
  return day <= daysInMonth;
}

export function MilestoneEditorModal({
  visible,
  milestone,
  onClose,
}: {
  visible: boolean;
  /** When set, edits the existing milestone; when null/undefined, creates a new one. */
  milestone?: Milestone | null;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const { caller, createMilestone, updateMilestone, deleteMilestone, showToast } = useBridgeStore();

  const isEdit = Boolean(milestone);
  const isAdmin = caller?.role === 'admin';

  const [title, setTitle] = useState('');
  const [description, setDescription] = useState('');
  const [status, setStatus] = useState<MilestoneStatus>('planned');
  const [targetDate, setTargetDate] = useState('');
  const [autoDrive, setAutoDrive] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);

  useEffect(() => {
    if (!visible) return;
    setTitle(milestone?.title ?? '');
    setDescription(milestone?.description ?? '');
    setStatus(milestone?.status ?? 'active');
    setTargetDate(milestone?.target_date ?? '');
    setAutoDrive(Boolean(milestone?.auto_drive));
    setConfirmDelete(false);
    setSubmitting(false);
    setDeleting(false);
  }, [visible, milestone]);

  const trimmedDate = targetDate.trim();
  const dateInvalid = trimmedDate.length > 0 && !isValidCalendarDate(trimmedDate);
  const canSubmit = title.trim().length > 0 && !dateInvalid && !submitting && !deleting;

  const handleSave = async () => {
    if (!canSubmit) return;
    setSubmitting(true);
    try {
      if (milestone) {
        const hadDate = Boolean(milestone.target_date);
        const clearTargetDate = hadDate && trimmedDate.length === 0;
        await updateMilestone(milestone.id, {
          title: title.trim(),
          description: description.trim(),
          status,
          target_date: trimmedDate.length > 0 ? trimmedDate : undefined,
          clear_target_date: clearTargetDate || undefined,
          ...(isAdmin ? { auto_drive: autoDrive } : {}),
        });
      } else {
        await createMilestone({
          title: title.trim(),
          description: description.trim(),
          status,
          target_date: trimmedDate.length > 0 ? trimmedDate : undefined,
          ...(isAdmin ? { auto_drive: autoDrive } : {}),
        });
      }
      onClose();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to save milestone', 'danger');
    } finally {
      setSubmitting(false);
    }
  };

  const handleDelete = async () => {
    if (!milestone || !isAdmin || deleting) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    setDeleting(true);
    try {
      await deleteMilestone(milestone.id);
      onClose();
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete milestone', 'danger');
    } finally {
      setDeleting(false);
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
            maxWidth: 520,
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
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
              <Icon name="sparkles" size={16} color={colors.accent} />
              <Text style={[typography.headline, { color: colors.text }]}>
                {isEdit ? 'Edit Milestone' : 'New Milestone'}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close"
              onPress={onClose}
              style={{
                width: 34,
                height: 34,
                borderRadius: radius.full,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={18} color={colors.textSecondary} />
            </Pressable>
          </View>

          <ScrollView
            contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}
            keyboardShouldPersistTaps="handled"
          >
            {/* Title */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                TITLE
              </Text>
              <BridgeTextInput
                value={title}
                onChangeText={setTitle}
                placeholder="e.g. v0.6 Roadmap & Autopilots"
                placeholderTextColor={colors.textMuted}
                maxLength={200}
                autoFocus={!isEdit}
                style={{
                  minHeight: MIN_TOUCH_TARGET,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  fontSize: 15,
                }}
              />
            </View>

            {/* Status */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                STATUS
              </Text>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 8 }}>
                {MILESTONE_STATUSES.map((opt) => {
                  const active = status === opt.key;
                  return (
                    <Pressable
                      key={opt.key}
                      accessibilityRole="button"
                      onPress={() => setStatus(opt.key)}
                      style={{
                        paddingHorizontal: spacing.md,
                        paddingVertical: 8,
                        borderRadius: radius.full,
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
                            fontWeight: active ? '700' : '500',
                          },
                        ]}
                      >
                        {opt.label}
                      </Text>
                    </Pressable>
                  );
                })}
              </View>
            </View>

            {/* Target date */}
            <View style={{ gap: 6 }}>
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                }}
              >
                <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                  TARGET DATE (OPTIONAL · YYYY-MM-DD)
                </Text>
                {trimmedDate.length > 0 ? (
                  <Pressable onPress={() => setTargetDate('')}>
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                      Clear
                    </Text>
                  </Pressable>
                ) : null}
              </View>
              <BridgeTextInput
                value={targetDate}
                onChangeText={setTargetDate}
                placeholder="2027-01-15"
                placeholderTextColor={colors.textMuted}
                autoCapitalize="none"
                autoCorrect={false}
                maxLength={10}
                style={{
                  minHeight: MIN_TOUCH_TARGET,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: dateInvalid ? colors.dangerBorder : colors.border,
                  paddingHorizontal: spacing.md,
                  fontSize: 14,
                  fontFamily: Platform.select({ ios: 'Menlo', default: 'monospace' }),
                }}
              />
              {dateInvalid ? (
                <Text style={[typography.caption, { color: colors.danger }]}>
                  Enter a valid calendar date in YYYY-MM-DD format.
                </Text>
              ) : null}
            </View>

            {/* Description */}
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
                DESCRIPTION (OPTIONAL)
              </Text>
              <BridgeTextInput
                value={description}
                onChangeText={setDescription}
                placeholder="Goals, deliverables, or exit criteria for this milestone…"
                placeholderTextColor={colors.textMuted}
                multiline
                style={{
                  minHeight: 84,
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

            {/* Autonomous drive (hub owner/admin only) */}
            {isAdmin ? (
              <View
                style={{
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: spacing.md,
                  paddingHorizontal: spacing.md,
                  paddingVertical: spacing.sm + 2,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  backgroundColor: autoDrive ? colors.accentSoft : colors.canvas,
                  borderWidth: 1,
                  borderColor: autoDrive ? colors.accentBorder : colors.border,
                }}
              >
                <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
                  <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
                    <Icon
                      name="now"
                      size={14}
                      color={autoDrive ? colors.accent : colors.textMuted}
                    />
                    <Text
                      style={[
                        typography.subhead,
                        { color: colors.text, fontWeight: '600' },
                      ]}
                    >
                      Autonomous drive
                    </Text>
                  </View>
                  <Text
                    style={[
                      typography.caption,
                      { color: colors.textSecondary, lineHeight: 17 },
                    ]}
                  >
                    Automatically hand out ready tasks and nudge stalled work under work-queue guardrails.
                  </Text>
                </View>
                <BridgeSwitch
                  accessibilityLabel="Autonomous drive"
                  value={autoDrive}
                  onValueChange={setAutoDrive}
                  disabled={submitting || deleting}
                />
              </View>
            ) : null}

            {/* Admin delete zone when editing */}
            {isEdit && isAdmin ? (
              <View
                style={{
                  marginTop: spacing.xs,
                  paddingTop: spacing.md,
                  borderTopWidth: 1,
                  borderTopColor: colors.borderSubtle,
                  gap: spacing.xs,
                }}
              >
                <Pressable
                  accessibilityRole="button"
                  disabled={deleting}
                  onPress={() => void handleDelete()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'center',
                    gap: 6,
                    minHeight: 40,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: confirmDelete ? colors.danger : colors.dangerSoft,
                    borderWidth: 1,
                    borderColor: colors.dangerBorder,
                    opacity: pressed || deleting ? 0.78 : 1,
                  })}
                >
                  {deleting ? (
                    <BridgeLoader
                      size="xs"
                      color={confirmDelete ? colors.onAccent : colors.danger}
                      accessibilityLabel="Deleting milestone"
                    />
                  ) : (
                    <Icon
                      name="x-circle"
                      size={15}
                      color={confirmDelete ? colors.onAccent : colors.danger}
                    />
                  )}
                  <Text
                    style={[
                      typography.subhead,
                      {
                        color: confirmDelete ? colors.onAccent : colors.danger,
                        fontWeight: '700',
                      },
                    ]}
                  >
                    {confirmDelete
                      ? 'Tap again to delete milestone'
                      : 'Delete Milestone (keeps all items)'}
                  </Text>
                </Pressable>
                {confirmDelete ? (
                  <Text style={[typography.caption, { color: colors.textMuted, textAlign: 'center' }]}>
                    Scheduled items are moved to Unscheduled and are never deleted.
                  </Text>
                ) : null}
              </View>
            ) : null}
          </ScrollView>

          {/* Footer */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'flex-end',
              gap: spacing.sm,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.md,
              borderTopWidth: 1,
              borderTopColor: colors.border,
            }}
          >
            <Pressable
              accessibilityRole="button"
              onPress={onClose}
              style={{
                minHeight: 40,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
                Cancel
              </Text>
            </Pressable>
            <Pressable
              accessibilityRole="button"
              disabled={!canSubmit}
              onPress={() => void handleSave()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 40,
                paddingHorizontal: spacing.lg,
                borderRadius: radius.md,
                backgroundColor: canSubmit ? colors.accent : colors.surfaceRaised,
                opacity: pressed ? 0.8 : 1,
              })}
            >
              {submitting ? (
                <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving milestone" />
              ) : null}
              <Text
                style={[
                  typography.subhead,
                  {
                    color: canSubmit ? colors.onAccent : colors.textMuted,
                    fontWeight: '700',
                  },
                ]}
              >
                {isEdit ? 'Save Changes' : 'Create Milestone'}
              </Text>
            </Pressable>
          </View>
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}
