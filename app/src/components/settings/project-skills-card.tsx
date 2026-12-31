import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeSwitch } from '@/components/bridge-switch';
import { Icon } from '@/components/icon';
import { countSkillEvalCases } from '@/lib/skill-evals';
import {
  canDeleteSkill,
  canEditSkillContent,
  canToggleProjectSkillOverride,
  describeSkillDisabledState,
  findShadowingSkill,
  formatSkillSourceMeta,
  formatSkillTurnModeLabel,
  isSkillEffectivelyEnabled,
  normalizeSkillActivation,
} from '@/lib/skill-triggers';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { CallerInfo, ProjectSkill } from '@/types/bridge';

import { SkillActivationBadge, SkillSourceBadge, SkillTriggerChips } from './project-skills-primitives';
import { SettingsSectionCard } from './settings-primitives';

export interface ProjectSkillCardProps {
  skill: ProjectSkill;
  allSkills: ReadonlyArray<ProjectSkill>;
  caller: Pick<CallerInfo, 'role'> | null | undefined;
  expanded: boolean;
  editing: boolean;
  confirmingDelete: boolean;
  toggling: boolean;
  overriding: boolean;
  deleting: boolean;
  onToggleExpanded: () => void;
  onCopy: () => void;
  onEval?: () => void;
  onEdit: () => void;
  onToggleEnabled: () => void;
  onToggleOverride: () => void;
  onRequestDelete: () => void;
  onConfirmDelete: () => void;
}

export function ProjectSkillCard({
  skill,
  allSkills,
  caller,
  expanded,
  editing,
  confirmingDelete,
  toggling,
  overriding,
  deleting,
  onToggleExpanded,
  onCopy,
  onEval,
  onEdit,
  onToggleEnabled,
  onToggleOverride,
  onRequestDelete,
  onConfirmDelete,
}: ProjectSkillCardProps) {
  const { colors } = useAppTheme();
  const activation = normalizeSkillActivation(skill.activation);
  const evalCount = countSkillEvalCases(skill);
  const canEdit = canEditSkillContent(skill, caller);
  const canDelete = canDeleteSkill(skill, caller);
  const canOverride = canToggleProjectSkillOverride(skill, caller);
  const shadowedBy = findShadowingSkill(skill, allSkills);
  const disabledState = describeSkillDisabledState(skill);
  const effective = isSkillEffectivelyEnabled(skill) && !shadowedBy;
  const busy = toggling || overriding || deleting;
  const actionsDisabled = busy || editing;
  const isGlobal = skill.source === 'hub_global';
  const shadowedSameName = allSkills.filter(
    (s) => s.id !== skill.id && s.name.trim().toLowerCase() === skill.name.trim().toLowerCase(),
  );

  return (
    <SettingsSectionCard>
      <View style={{ gap: spacing.xs }}>
        <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.sm }}>
          <View style={{ flex: 1, minWidth: 160, gap: 4 }}>
            <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
              <Text
                selectable
                style={[typography.headline, { color: effective ? colors.text : colors.textMuted, fontSize: 15 }]}
              >
                {skill.name}
              </Text>
              <SkillSourceBadge source={skill.source} />
              <SkillActivationBadge mode={activation.mode} />
              {disabledState.canonicalDisabledLabel ? (
                <Badge label={disabledState.canonicalDisabledLabel} tone="muted" />
              ) : null}
              {disabledState.projectOverriddenDisabled ? (
                <Badge label="Disabled for this project" tone="danger" icon="pause" />
              ) : null}
              {editing ? <Badge label="Editing" tone="accent" /> : null}
              {shadowedBy ? (
                <Badge
                  label={
                    isSkillEffectivelyEnabled(shadowedBy)
                      ? `Overridden by ${formatSkillSourceMeta(shadowedBy.source).label.toLowerCase()} skill`
                      : `Suppressed by ${formatSkillSourceMeta(shadowedBy.source).label.toLowerCase()} skill`
                  }
                  tone="warning"
                />
              ) : null}
            </View>
            {skill.description ? (
              <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                {skill.description}
              </Text>
            ) : null}
            {skill.path ? (
              <Text selectable style={[typography.mono, { color: colors.textMuted, fontSize: 11 }]}>
                {skill.path}
              </Text>
            ) : null}
          </View>

          {canOverride ? (
            <View style={{ alignItems: 'flex-end', gap: 2 }}>
              <BridgeSwitch
                value={disabledState.projectSwitchValue}
                disabled={actionsDisabled || disabledState.projectSwitchDisabled}
                onValueChange={onToggleOverride}
              />
              <Text style={[typography.caption, { color: colors.textMuted, fontSize: 10.5 }]}>This project</Text>
            </View>
          ) : canEdit && !isGlobal ? (
            <BridgeSwitch value={skill.enabled} disabled={actionsDisabled} onValueChange={onToggleEnabled} />
          ) : null}
        </View>

        <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6, paddingTop: 2 }}>
          {skill.modes.length === 0 ? (
            <Badge label="All modes" tone="accent" />
          ) : (
            skill.modes.map((m) => <Badge key={m} label={formatSkillTurnModeLabel(m)} tone="neutral" />)
          )}
          <Badge label={`${Array.from(skill.body).length.toLocaleString()} chars`} tone="muted" />
          {evalCount > 0 ? (
            <Badge
              label={`${evalCount} ${evalCount === 1 ? 'eval' : 'evals'}`}
              tone="success"
              icon="check-circle"
            />
          ) : null}
        </View>

        <SkillTriggerChips skill={skill} />

        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
            paddingTop: spacing.xs,
            borderTopWidth: 1,
            borderTopColor: colors.borderSubtle,
          }}
        >
          <Pressable
            accessibilityRole="button"
            onPress={onToggleExpanded}
            style={({ pressed }) => ({
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: 32,
              paddingRight: spacing.sm,
              opacity: pressed ? 0.75 : 1,
            })}
          >
            <Icon name={expanded ? 'chevron-up' : 'chevron-down'} size={14} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
              {expanded ? 'Hide playbook' : 'View playbook'}
            </Text>
          </Pressable>

          <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: spacing.xs }}>
            {evalCount > 0 && onEval ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Run evals for ${skill.name}`}
                onPress={onEval}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 32,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.successBorder,
                  backgroundColor: colors.successSoft,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Icon name="check-circle" size={12} color={colors.success} />
                <Text style={[typography.caption, { color: colors.success, fontWeight: '600' }]}>Eval</Text>
              </Pressable>
            ) : null}

            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`Copy ${skill.name} playbook`}
              onPress={onCopy}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 4,
                minHeight: 32,
                paddingHorizontal: spacing.sm,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.canvas,
                opacity: pressed ? 0.75 : 1,
              })}
            >
              <Icon name="copy" size={12} color={colors.textSecondary} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>Copy</Text>
            </Pressable>

            {canEdit ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`Edit ${skill.name}`}
                disabled={actionsDisabled}
                onPress={onEdit}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 4,
                  minHeight: 32,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  backgroundColor: colors.accentSoft,
                  opacity: actionsDisabled ? 0.5 : pressed ? 0.75 : 1,
                })}
              >
                <Icon name="edit" size={12} color={colors.accent} />
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
                  {editing ? 'Editing' : 'Edit'}
                </Text>
              </Pressable>
            ) : null}

            {canDelete ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={confirmingDelete ? 'Cancel delete' : `Delete ${skill.name}`}
                disabled={actionsDisabled}
                onPress={onRequestDelete}
                style={({ pressed }) => ({
                  minHeight: 32,
                  paddingHorizontal: spacing.sm,
                  borderRadius: radius.sm,
                  justifyContent: 'center',
                  borderWidth: 1,
                  borderColor: colors.dangerBorder,
                  backgroundColor: colors.dangerSoft,
                  opacity: actionsDisabled ? 0.5 : pressed ? 0.75 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.danger, fontWeight: '600' }]}>
                  {confirmingDelete ? 'Cancel' : 'Delete'}
                </Text>
              </Pressable>
            ) : null}
          </View>
        </View>

        {confirmingDelete && !editing && canDelete ? (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              flexWrap: 'wrap',
              gap: spacing.sm,
              padding: spacing.sm,
              borderRadius: radius.sm,
              backgroundColor: colors.dangerSoft,
              borderWidth: 1,
              borderColor: colors.dangerBorder,
            }}
          >
            <Text style={[typography.caption, { color: colors.danger, flex: 1, minWidth: 160 }]}>
              {isGlobal
                ? `Delete Hub-global "${skill.name}"? It is removed from every project.`
                : `Delete "${skill.name}"?${shadowedSameName.length > 0 ? ' The repo or Hub skill with this name will apply again.' : ''}`}
            </Text>
            <Pressable
              accessibilityRole="button"
              disabled={busy}
              onPress={onConfirmDelete}
              style={({ pressed }) => ({
                minHeight: 32,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                justifyContent: 'center',
                backgroundColor: colors.danger,
                opacity: busy ? 0.5 : pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                {deleting ? 'Deleting…' : 'Confirm Delete'}
              </Text>
            </Pressable>
          </View>
        ) : null}

        {expanded ? (
          <View
            style={{
              padding: spacing.sm + 2,
              borderRadius: radius.sm,
              backgroundColor: colors.codeBg,
              borderWidth: 1,
              borderColor: colors.borderSubtle,
            }}
          >
            <Text selectable style={[typography.mono, { color: colors.text, fontSize: 12, lineHeight: 18 }]}>
              {skill.body}
            </Text>
          </View>
        ) : null}
      </View>
    </SettingsSectionCard>
  );
}
