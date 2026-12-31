import React from 'react';
import { Pressable, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type {
  BuildPriority,
  Project,
  ProjectDispatchSettings,
  ProjectDispatchSettingsPatch,
  ToolchainPreset,
} from '@/types/bridge';

import { ProjectToolchainsCard } from './project-toolchains-card';
import { SettingsSectionCard } from './settings-primitives';
import { VerifySuitesEditor } from './verify-suites-editor';

const BUILD_PRIORITY_OPTIONS: {
  id: BuildPriority;
  label: string;
  niceLabel: string;
}[] = [
  { id: 'high', label: 'High', niceLabel: 'nice +4' },
  { id: 'normal', label: 'Normal', niceLabel: 'nice +10' },
  { id: 'low', label: 'Low', niceLabel: 'nice +15' },
];

export interface ProjectBuildTabProps {
  project: Project;
  settings?: ProjectDispatchSettings;
  effectiveToolchains: ToolchainPreset[];
  activeBuildPriority: BuildPriority;
  localBuildPriority: BuildPriority | null;
  isAdmin: boolean;
  savingPerms: boolean;
  onPatchPerms: (patch: ProjectDispatchSettingsPatch) => Promise<boolean>;
  onSelectBuildPriority: (next: BuildPriority | null) => void;
}

export function ProjectBuildTab({
  project,
  settings,
  effectiveToolchains,
  activeBuildPriority,
  localBuildPriority,
  isAdmin,
  savingPerms,
  onPatchPerms,
  onSelectBuildPriority,
}: ProjectBuildTabProps) {
  const { colors } = useAppTheme();

  return (
    <View style={{ gap: spacing.md }}>
      {/* Per-Project Toolchains & Allowed Commands */}
      <ProjectToolchainsCard
        projectName={project.name}
        settings={settings}
        isAdmin={isAdmin}
        saving={savingPerms}
        hasVerifySuites={(settings?.verify_suites?.length ?? 0) > 0}
        onPatch={onPatchPerms}
      />

      {/* Admin-Defined Hub Verification Suites */}
      <VerifySuitesEditor
        suites={settings?.verify_suites ?? []}
        projectName={project.name}
        activeToolchains={effectiveToolchains}
        isAdmin={isAdmin}
        saving={savingPerms}
        onSaveSuites={(next) => onPatchPerms({ verify_suites: next })}
      />

      {/* Build Priority & CPU */}
      <SettingsSectionCard>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            flexWrap: 'wrap',
            gap: spacing.xs,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs,
              flexWrap: 'wrap',
              flex: 1,
              minWidth: 0,
            }}
          >
            <Icon name="terminal" size={15} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.text }]}>
              Build Priority &amp; CPU
            </Text>
            {settings?.build_priority != null ? (
              <Badge label="Override" tone="accent" />
            ) : localBuildPriority ? (
              <Badge label="toml default" tone="muted" />
            ) : (
              <Badge label="Default" tone="muted" />
            )}
          </View>
          {isAdmin && settings?.build_priority != null ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Reset build priority to default"
              disabled={savingPerms}
              onPress={() => onSelectBuildPriority(null)}
              style={{ paddingHorizontal: 6, paddingVertical: 4 }}
            >
              <Text style={[typography.caption, { color: colors.textMuted }]}>Reset</Text>
            </Pressable>
          ) : null}
        </View>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Controls build queue ordering and OS CPU priority so builds never starve the Bridge Hub.
        </Text>
        <View
          accessibilityRole="radiogroup"
          accessibilityLabel="Build Priority and CPU"
          style={{
            flexDirection: 'row',
            backgroundColor: colors.canvas,
            borderRadius: radius.md,
            borderCurve: 'continuous',
            padding: 3,
            gap: 3,
            borderWidth: 1,
            borderColor: colors.border,
            marginTop: 2,
          }}
        >
          {BUILD_PRIORITY_OPTIONS.map((option) => {
            const active = activeBuildPriority === option.id;
            return (
              <Pressable
                key={option.id}
                accessibilityRole="radio"
                accessibilityState={{ selected: active, disabled: !isAdmin || savingPerms }}
                disabled={!isAdmin || savingPerms}
                onPress={() => onSelectBuildPriority(option.id)}
                style={({ pressed }) => ({
                  flex: 1,
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: 1,
                  minHeight: 42,
                  paddingHorizontal: spacing.xs,
                  paddingVertical: 5,
                  borderRadius: radius.sm,
                  borderCurve: 'continuous',
                  backgroundColor: active ? colors.accentSoft : 'transparent',
                  borderWidth: 1,
                  borderColor: active ? colors.accentBorder : 'transparent',
                  opacity: !isAdmin
                    ? 0.72
                    : savingPerms && !active
                      ? 0.6
                      : pressed && !active
                        ? 0.72
                        : 1,
                })}
              >
                <Text
                  numberOfLines={1}
                  style={[
                    typography.caption,
                    {
                      color: active ? colors.accent : colors.textSecondary,
                      fontWeight: active ? '700' : '600',
                    },
                  ]}
                >
                  {option.label}
                </Text>
                <Text
                  numberOfLines={1}
                  style={[
                    typography.mono,
                    {
                      fontSize: 10,
                      lineHeight: 13,
                      color: active ? colors.accent : colors.textMuted,
                    },
                  ]}
                >
                  {option.niceLabel}
                </Text>
              </Pressable>
            );
          })}
        </View>
      </SettingsSectionCard>
    </View>
  );
}
