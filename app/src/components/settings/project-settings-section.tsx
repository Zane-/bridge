import React from 'react';
import { ActivityIndicator, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';

import { SettingsSectionCard } from './settings-primitives';

export function ProjectSettingsSection() {
  const { colors } = useAppTheme();
  const {
    projects,
    activeProject,
    activeProjectSlug,
    bridges,
    syncingGitHub,
    selectProject,
    syncGitHub,
    copyText,
  } = useBridgeStore();

  return (
    <View style={{ gap: spacing.md }}>
      {projects.length > 1 ? (
        <View style={{ gap: spacing.xs }}>
          <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600' }]}>
            ACTIVE PROJECT
          </Text>
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            contentContainerStyle={{ gap: spacing.sm, paddingRight: spacing.lg }}
          >
            {projects.map((p) => {
              const active = p.slug === activeProjectSlug;
              return (
                <Pressable
                  key={p.slug}
                  accessibilityRole="button"
                  onPress={() => {
                    if (!active) void selectProject(p.slug);
                  }}
                  style={{
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.full,
                    justifyContent: 'center',
                    backgroundColor: active ? colors.accentSoft : colors.surface,
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : colors.border,
                  }}
                >
                  <Text
                    style={[
                      typography.subhead,
                      { color: active ? colors.accent : colors.textSecondary, fontWeight: '600' },
                    ]}
                  >
                    {p.name}
                  </Text>
                </Pressable>
              );
            })}
          </ScrollView>
        </View>
      ) : null}

      {activeProject ? (
        <SettingsSectionCard>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              gap: spacing.sm,
            }}
          >
            <View style={{ flex: 1, minWidth: 160 }}>
              <Text style={[typography.headline, { color: colors.text }]}>{activeProject.name}</Text>
              <Text style={[typography.mono, { color: colors.textMuted, fontSize: 12 }]}>
                {activeProject.repo || activeProject.slug}
              </Text>
            </View>

            <Pressable
              accessibilityRole="button"
              disabled={syncingGitHub}
              onPress={() => void syncGitHub()}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 38,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.accent,
                opacity: syncingGitHub ? 0.55 : pressed ? 0.8 : 1,
              })}
            >
              {syncingGitHub ? (
                <ActivityIndicator size="small" color={colors.onAccent} />
              ) : (
                <Icon name="refresh" size={15} color={colors.onAccent} />
              )}
              <Text style={[typography.subhead, { color: colors.onAccent, fontWeight: '600' }]}>
                Sync GitHub PRs
              </Text>
            </Pressable>
          </View>

          {activeProject.goal ? (
            <View style={{ gap: 4 }}>
              <Text style={[typography.caption, { color: colors.textMuted }]}>GOAL</Text>
              <Text selectable style={[typography.body, { color: colors.textSecondary }]}>
                {activeProject.goal}
              </Text>
            </View>
          ) : null}

          {activeProject.codepaths.length > 0 ? (
            <View style={{ gap: 6 }}>
              <Text style={[typography.caption, { color: colors.textMuted }]}>CODEPATHS</Text>
              <View style={{ gap: 6 }}>
                {activeProject.codepaths.map((cp) => (
                  <Pressable
                    key={cp}
                    onPress={() => void copyText(cp, 'Copied codepath')}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: spacing.sm,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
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
                      style={[typography.mono, { color: colors.textSecondary, flex: 1 }]}
                    >
                      {cp}
                    </Text>
                    <Icon name="copy" size={14} color={colors.textMuted} />
                  </Pressable>
                ))}
              </View>
            </View>
          ) : null}

          {activeProject.conventions ? (
            <View style={{ gap: 4 }}>
              <Text style={[typography.caption, { color: colors.textMuted }]}>CONVENTIONS</Text>
              <Text selectable style={[typography.subhead, { color: colors.textSecondary }]}>
                {activeProject.conventions}
              </Text>
            </View>
          ) : null}

          <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
            <Badge
              label={
                bridges.github.connected
                  ? `GitHub · ${bridges.github.repo || 'connected'}`
                  : 'GitHub · inactive'
              }
              tone={bridges.github.connected ? 'success' : 'muted'}
              icon="code-branch"
            />
            {activeProject.discord_channel_id || bridges.discord.channel_id ? (
              <Badge
                label={`Discord · ${activeProject.discord_channel_id || bridges.discord.channel_id}`}
                tone={bridges.discord.connected ? 'accent' : 'neutral'}
                icon="hash"
              />
            ) : null}
          </View>
        </SettingsSectionCard>
      ) : (
        <SettingsSectionCard>
          <Text style={[typography.subhead, { color: colors.textMuted }]}>
            No active project selected.
          </Text>
        </SettingsSectionCard>
      )}
    </View>
  );
}
