import * as Haptics from 'expo-haptics';
import React, { useState } from 'react';
import { Modal, Platform, Pressable, Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { GoalAutonomy, UpdateGoalAutonomyInput } from '@/types/bridge';

export interface GoalSettingsModalProps {
  topOffset: number;
  autonomy: GoalAutonomy;
  /** The project's own switches; a goal never has more autonomy than its project. */
  projectAgentEdits: boolean;
  projectAutoMerge: boolean;
  saving: boolean;
  onChange: (patch: UpdateGoalAutonomyInput) => void;
  onClose: () => void;
}

function tapFeedback() {
  if (Platform.OS !== 'web') {
    void Haptics.selectionAsync().catch(() => {});
  }
}

function SettingToggleRow({
  label,
  subtitle,
  value,
  disabled,
  onToggle,
}: {
  label: string;
  subtitle: string;
  value: boolean;
  disabled: boolean;
  onToggle: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="switch"
      accessibilityState={{ checked: value, disabled }}
      disabled={disabled}
      onPress={() => {
        tapFeedback();
        onToggle();
      }}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        gap: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: 9,
        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
        opacity: disabled ? 0.6 : 1,
      })}
    >
      <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
        <Text style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}>
          {label}
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}>
          {subtitle}
        </Text>
      </View>
      <View
        style={{
          width: 38,
          height: 22,
          borderRadius: 11,
          padding: 2,
          justifyContent: 'center',
          backgroundColor: value ? colors.accent : colors.surfaceMuted,
          borderWidth: 1,
          borderColor: value ? colors.accentBorder : colors.border,
        }}
      >
        <View
          style={{
            width: 16,
            height: 16,
            borderRadius: 8,
            backgroundColor: value ? colors.onAccent : colors.textSecondary,
            alignSelf: value ? 'flex-end' : 'flex-start',
          }}
        />
      </View>
    </Pressable>
  );
}

function ConfirmButton({
  label,
  primary,
  onPress,
}: {
  label: string;
  primary?: boolean;
  onPress: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="button"
      onPress={() => {
        tapFeedback();
        onPress();
      }}
      style={({ pressed }) => ({
        flex: 1,
        alignItems: 'center',
        paddingVertical: 7,
        borderRadius: radius.sm,
        borderWidth: 1,
        borderColor: primary ? colors.accentBorder : colors.border,
        backgroundColor: primary ? colors.accentSoft : colors.surface,
        opacity: pressed ? 0.78 : 1,
      })}
    >
      <Text
        style={[
          typography.caption,
          { color: primary ? colors.accent : colors.textSecondary, fontWeight: '700' },
        ]}
      >
        {label}
      </Text>
    </Pressable>
  );
}

/** Per-goal autonomy dropdown, anchored under the gear like the diff view settings. */
export function GoalSettingsModal({
  topOffset,
  autonomy,
  projectAgentEdits,
  projectAutoMerge,
  saving,
  onChange,
  onClose,
}: GoalSettingsModalProps) {
  const { colors } = useAppTheme();
  const [confirmingAutoMerge, setConfirmingAutoMerge] = useState(false);

  const agentEditsNote = !projectAgentEdits
    ? 'Off for the whole project, so agents only reply'
    : autonomy.agent_edits
      ? 'Agents may edit code when another agent asks'
      : 'Agents only reply unless you ask';
  const autoMergeNote = !autonomy.auto_merge
    ? 'Each PR waits for your approval'
    : projectAutoMerge
      ? 'PRs merge after cross-model review'
      : 'Project auto-merge is off, so PRs still wait for you';

  return (
    <Modal visible transparent animationType="fade" onRequestClose={onClose}>
      <Pressable style={{ flex: 1, backgroundColor: 'rgba(6, 10, 18, 0.35)' }} onPress={onClose}>
        <Pressable
          onPress={(e) => e.stopPropagation()}
          style={{
            position: 'absolute',
            top: topOffset,
            right: spacing.md,
            width: 292,
            maxWidth: '92%',
            backgroundColor: colors.surface,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            boxShadow: colors.shadowCard,
            overflow: 'hidden',
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
              backgroundColor: colors.surfaceRaised,
            }}
          >
            <Icon name="settings" size={14} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.text, fontWeight: '700', fontSize: 12.5 }]}>
              Goal Autonomy
            </Text>
          </View>

          <View style={{ paddingVertical: 4 }}>
            <SettingToggleRow
              label="Autonomous edits"
              subtitle={agentEditsNote}
              value={autonomy.agent_edits}
              disabled={saving}
              onToggle={() => onChange({ agent_edits: !autonomy.agent_edits })}
            />
            <SettingToggleRow
              label="Auto-merge PRs"
              subtitle={autoMergeNote}
              value={autonomy.auto_merge}
              disabled={saving}
              onToggle={() => {
                if (autonomy.auto_merge) {
                  onChange({ auto_merge: false });
                } else {
                  setConfirmingAutoMerge(true);
                }
              }}
            />
          </View>

          {confirmingAutoMerge && !autonomy.auto_merge ? (
            <View
              style={{
                gap: spacing.xs,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderTopWidth: 1,
                borderTopColor: colors.borderSubtle,
              }}
            >
              <Text style={[typography.caption, { color: colors.text }]}>
                {"Let this goal's PRs merge without your approval?"}
              </Text>
              <View style={{ flexDirection: 'row', gap: spacing.xs }}>
                <ConfirmButton label="Cancel" onPress={() => setConfirmingAutoMerge(false)} />
                <ConfirmButton
                  label="Allow"
                  primary
                  onPress={() => {
                    setConfirmingAutoMerge(false);
                    onChange({ auto_merge: true });
                  }}
                />
              </View>
            </View>
          ) : null}
        </Pressable>
      </Pressable>
    </Modal>
  );
}
