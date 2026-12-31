import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { Project } from '@/types/bridge';

import { SettingsGroup, SettingsRow, SettingsSectionCard } from './settings-primitives';

export interface ProjectGeneralTabProps {
  project: Project;
  isAdmin: boolean;
  name: string;
  onChangeName: (v: string) => void;
  defaultBranch: string;
  onChangeDefaultBranch: (v: string) => void;
  repo: string;
  onChangeRepo: (v: string) => void;
  discordChannelId: string;
  onChangeDiscordChannelId: (v: string) => void;
  goal: string;
  onChangeGoal: (v: string) => void;
  conventions: string;
  onChangeConventions: (v: string) => void;
  codepathsText: string;
  onChangeCodepathsText: (v: string) => void;
  metaDirty: boolean;
  savingMeta: boolean;
  onSaveMeta: () => void;
  onCopyCodepath: (cp: string) => void;
  onOpenMembers: () => void;
}

export function ProjectGeneralTab({
  project,
  isAdmin,
  name,
  onChangeName,
  defaultBranch,
  onChangeDefaultBranch,
  repo,
  onChangeRepo,
  discordChannelId,
  onChangeDiscordChannelId,
  goal,
  onChangeGoal,
  conventions,
  onChangeConventions,
  codepathsText,
  onChangeCodepathsText,
  metaDirty,
  savingMeta,
  onSaveMeta,
  onCopyCodepath,
  onOpenMembers,
}: ProjectGeneralTabProps) {
  const { colors } = useAppTheme();

  const inputStyle = {
    minHeight: 40,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    borderRadius: radius.sm,
    borderWidth: 1,
    borderColor: colors.border,
    backgroundColor: colors.canvas,
    color: colors.text,
  };
  const readOnlyInputStyle = {
    ...inputStyle,
    backgroundColor: colors.surfaceMuted,
    color: colors.textSecondary,
    opacity: 0.78,
  };

  return (
    <View style={{ gap: spacing.md }}>
      {isAdmin ? (
        <SettingsGroup title="People">
          <SettingsRow
            isFirst
            icon="hub"
            iconTone="success"
            title="Members & invites"
            subtitle="Invite collaborators, set roles and choose who can give your agents work"
            showChevron
            onPress={onOpenMembers}
            accessibilityLabel={`Manage members of ${project.name}`}
          />
        </SettingsGroup>
      ) : null}

      {/* Project Metadata & Codepaths Editor */}
      <SettingsSectionCard>
        <View style={{ gap: 4 }}>
          <Text style={[typography.headline, { color: colors.text }]}>
            Project Details &amp; Codepaths
          </Text>
          {!isAdmin ? (
            <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
              Default branch, GitHub repo, and codepaths are admin-only and shown read-only. You can still update the other fields.
            </Text>
          ) : null}
        </View>

        <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
          <View style={{ flex: 1, minWidth: 160, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Name
            </Text>
            <BridgeTextInput
              value={name}
              onChangeText={onChangeName}
              editable={!savingMeta}
              style={[typography.body, inputStyle]}
            />
          </View>
          <View style={{ flex: 1, minWidth: 120, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              {isAdmin ? 'Default Branch' : 'Default Branch (Admin only)'}
            </Text>
            <BridgeTextInput
              value={defaultBranch}
              onChangeText={onChangeDefaultBranch}
              autoCapitalize="none"
              autoCorrect={false}
              editable={isAdmin && !savingMeta}
              style={[typography.mono, isAdmin ? inputStyle : readOnlyInputStyle]}
            />
          </View>
        </View>

        <View style={{ flexDirection: 'row', gap: spacing.sm, flexWrap: 'wrap' }}>
          <View style={{ flex: 1, minWidth: 160, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              {isAdmin ? 'GitHub Repo' : 'GitHub Repo (Admin only)'}
            </Text>
            <BridgeTextInput
              value={repo}
              onChangeText={onChangeRepo}
              placeholder={isAdmin ? 'owner/repo' : 'Not configured'}
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={isAdmin && !savingMeta}
              style={[typography.mono, isAdmin ? inputStyle : readOnlyInputStyle]}
            />
          </View>
          <View style={{ flex: 1, minWidth: 140, gap: 5 }}>
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
              Discord Channel ID
            </Text>
            <BridgeTextInput
              value={discordChannelId}
              onChangeText={onChangeDiscordChannelId}
              placeholder="Optional"
              placeholderTextColor={colors.textMuted}
              autoCapitalize="none"
              autoCorrect={false}
              editable={!savingMeta}
              style={[typography.mono, inputStyle]}
            />
          </View>
        </View>

        <View style={{ gap: 5 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            Goal
          </Text>
          <BridgeTextInput
            value={goal}
            onChangeText={onChangeGoal}
            multiline
            editable={!savingMeta}
            style={[typography.body, inputStyle, { minHeight: 64, textAlignVertical: 'top' }]}
          />
        </View>

        <View style={{ gap: 5 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            Conventions
          </Text>
          <BridgeTextInput
            value={conventions}
            onChangeText={onChangeConventions}
            multiline
            editable={!savingMeta}
            style={[typography.body, inputStyle, { minHeight: 64, textAlignVertical: 'top' }]}
          />
        </View>

        <View style={{ gap: 6 }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            {isAdmin ? 'Codepaths (one per line)' : 'Codepaths (Admin only)'}
          </Text>
          <BridgeTextInput
            value={codepathsText}
            onChangeText={onChangeCodepathsText}
            placeholder={isAdmin ? undefined : 'Not configured'}
            placeholderTextColor={colors.textMuted}
            autoCapitalize="none"
            autoCorrect={false}
            multiline
            editable={isAdmin && !savingMeta}
            style={[
              typography.mono,
              isAdmin ? inputStyle : readOnlyInputStyle,
              { minHeight: 58, textAlignVertical: 'top' },
            ]}
          />
          {project.codepaths.length > 0 ? (
            <View style={{ gap: 6, paddingTop: 2 }}>
              {project.codepaths.map((cp) => (
                <Pressable
                  key={cp}
                  onPress={() => onCopyCodepath(cp)}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: spacing.sm,
                    paddingHorizontal: spacing.md,
                    paddingVertical: spacing.xs + 2,
                    borderRadius: radius.sm,
                    backgroundColor: colors.codeBg,
                    borderWidth: 1,
                    borderColor: colors.borderSubtle,
                    opacity: pressed ? 0.8 : 1,
                  })}
                >
                  <Text
                    selectable
                    numberOfLines={1}
                    style={[typography.mono, { color: colors.textSecondary, flex: 1, fontSize: 12 }]}
                  >
                    {cp}
                  </Text>
                  <Icon name="copy" size={14} color={colors.textMuted} />
                </Pressable>
              ))}
            </View>
          ) : null}
        </View>

        <View style={{ flexDirection: 'row', justifyContent: 'flex-end' }}>
          <Pressable
            accessibilityRole="button"
            disabled={!metaDirty || savingMeta || !name.trim()}
            onPress={onSaveMeta}
            style={({ pressed }) => ({
              minHeight: 40,
              paddingHorizontal: spacing.lg,
              borderRadius: radius.md,
              flexDirection: 'row',
              alignItems: 'center',
              gap: 6,
              backgroundColor: colors.accent,
              opacity: !metaDirty || savingMeta || !name.trim() ? 0.45 : pressed ? 0.82 : 1,
            })}
          >
            {savingMeta ? (
              <BridgeLoader size="xs" color={colors.onAccent} accessibilityLabel="Saving settings" />
            ) : (
              <Icon name="check" size={15} color={colors.onAccent} />
            )}
            <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '700' }]}>
              Save Changes
            </Text>
          </Pressable>
        </View>
      </SettingsSectionCard>
    </View>
  );
}
