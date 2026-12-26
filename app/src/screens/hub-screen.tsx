import { useRouter } from 'expo-router';
import React, { useCallback, useMemo, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  Switch,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { Icon } from '@/components/icon';
import {
  AgentsSettingsSection,
  AppearanceSettingsSection,
  ChangelogSettingsSection,
  McpSettingsSection,
  ProjectSettingsSection,
  SessionSettingsSection,
  SETTINGS_CATEGORIES,
  SETTINGS_MODULES,
  SettingsGroup,
  SettingsRow,
  type SettingsModuleId,
} from '@/components/settings';
import { useBridgeStore } from '@/state/bridge-store';
import {
  DESKTOP_BREAKPOINT,
  MIN_TOUCH_TARGET,
  radius,
  spacing,
  typography,
  useAppTheme,
} from '@/theme';

export function HubScreen() {
  const { colors, mode, toggleMode } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;

  const {
    agents,
    agentTelemetry,
    activeProject,
    caller,
    connectionState,
    devNoAuth,
    latestRelease,
    hasUnseenRelease,
    openWhatsNew,
  } = useBridgeStore();

  // Mobile starts on the grouped index (null) and drills into modules; desktop defaults to Project.
  const [selectedModule, setSelectedModule] = useState<SettingsModuleId | null>(null);
  const desktopModule: SettingsModuleId = selectedModule ?? 'project';
  const activeMeta = useMemo(
    () => SETTINGS_MODULES.find((m) => m.id === (isDesktop ? desktopModule : selectedModule)) ?? null,
    [desktopModule, isDesktop, selectedModule],
  );

  const handleOpenTour = useCallback(
    (version: string) => {
      router.back();
      setTimeout(() => openWhatsNew(version), 140);
    },
    [openWhatsNew, router],
  );

  const handleSignedOut = useCallback(() => {
    router.back();
  }, [router]);

  const agentsSummary = useMemo(() => {
    if (agentTelemetry.length > 0) {
      const activeCount = agentTelemetry.filter(
        (a) => a.state === 'working' || a.state === 'listening' || a.state === 'needs_input',
      ).length;
      const silentCount = agentTelemetry.filter((a) => a.stale).length;
      if (silentCount > 0) return `${silentCount} silent`;
      return `${activeCount}/${agentTelemetry.length} active`;
    }
    const online = agents.filter((a) => a.online).length;
    return `${online}/${agents.length} online`;
  }, [agentTelemetry, agents]);

  const authSummary = devNoAuth
    ? 'Dev'
    : Platform.OS === 'web'
      ? 'Cookie'
      : 'SecureStore';

  const renderModuleContent = (moduleId: SettingsModuleId) => {
    switch (moduleId) {
      case 'project':
        return <ProjectSettingsSection />;
      case 'agents':
        return <AgentsSettingsSection />;
      case 'appearance':
        return <AppearanceSettingsSection />;
      case 'mcp':
        return <McpSettingsSection />;
      case 'session':
        return <SessionSettingsSection onSignedOut={handleSignedOut} />;
      case 'changelog':
        return <ChangelogSettingsSection onOpenTour={handleOpenTour} />;
    }
  };

  // Native iOS modal pageSheet already sits below the Dynamic Island; avoid top double-padding.
  const headerTopPadding = Platform.OS === 'ios' ? spacing.sm : insets.top;

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      {/* Modal header */}
      <View
        style={{
          paddingTop: headerTopPadding,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        {Platform.OS === 'ios' ? (
          <View
            style={{
              width: 38,
              height: 4,
              borderRadius: 2,
              backgroundColor: colors.neutralBorder,
              alignSelf: 'center',
              marginBottom: 4,
            }}
          />
        ) : null}
        <View
          style={{
            minHeight: 52,
            paddingHorizontal: spacing.lg,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flex: 1, minWidth: 0 }}>
            {!isDesktop && selectedModule ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Back to Settings"
                onPress={() => setSelectedModule(null)}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 2,
                  minHeight: MIN_TOUCH_TARGET,
                  paddingRight: spacing.sm,
                  opacity: pressed ? 0.7 : 1,
                })}
              >
                <Icon name="chevron-left" size={18} color={colors.accent} />
                <Text style={[typography.headline, { color: colors.accent }]}>Settings</Text>
              </Pressable>
            ) : (
              <Text numberOfLines={1} style={[typography.title, { color: colors.text }]}>
                Settings
              </Text>
            )}
          </View>

          {!isDesktop && activeMeta ? (
            <Text
              numberOfLines={1}
              style={[
                typography.headline,
                { color: colors.text, flexShrink: 1, textAlign: 'center' },
              ]}
            >
              {activeMeta.title}
            </Text>
          ) : null}

          <View style={{ flex: !isDesktop && selectedModule ? 1 : 0, alignItems: 'flex-end' }}>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close Settings"
              onPress={() => router.back()}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={22} color={colors.textSecondary} />
            </Pressable>
          </View>
        </View>
      </View>

      {isDesktop ? (
        /* Desktop two-pane modular settings layout */
        <View
          style={{
            flex: 1,
            flexDirection: 'row',
            maxWidth: 980,
            width: '100%',
            alignSelf: 'center',
          }}
        >
          {/* Modular Category Sidebar */}
          <ScrollView
            style={{
              width: 268,
              flexGrow: 0,
              borderRightWidth: 1,
              borderRightColor: colors.border,
              backgroundColor: colors.surface,
            }}
            contentContainerStyle={{
              padding: spacing.md,
              paddingBottom: insets.bottom + spacing.xl,
              gap: spacing.lg,
            }}
          >
            {/* Compact account badge */}
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                gap: spacing.sm,
                padding: spacing.sm,
                borderRadius: radius.md,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.borderSubtle,
              }}
            >
              <Avatar
                name={caller?.agent_id || 'Bridge'}
                agentId={caller?.agent_id}
                size={36}
                online={connectionState === 'live'}
                isAdmin={caller?.role === 'admin'}
              />
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                  {caller?.agent_id || 'Bridge'}
                </Text>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {`${activeProject?.name || 'Workspace'} · ${connectionState === 'live' ? 'Live' : connectionState}`}
                </Text>
              </View>
            </View>

            {SETTINGS_CATEGORIES.map((cat) => {
              const mods = SETTINGS_MODULES.filter((m) => m.category === cat.id);
              return (
                <View key={cat.id} style={{ gap: 4 }}>
                  <Text
                    style={[
                      typography.sectionTitle,
                      { color: colors.textMuted, paddingHorizontal: spacing.sm, marginBottom: 2 },
                    ]}
                  >
                    {cat.label}
                  </Text>
                  {mods.map((mod) => {
                    const active = desktopModule === mod.id;
                    const showNew = mod.id === 'changelog' && hasUnseenRelease;
                    return (
                      <Pressable
                        key={mod.id}
                        accessibilityRole="tab"
                        accessibilityState={{ selected: active }}
                        onPress={() => setSelectedModule(mod.id)}
                        style={({ pressed }) => ({
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: spacing.sm,
                          minHeight: 40,
                          paddingHorizontal: spacing.sm,
                          paddingVertical: 8,
                          borderRadius: radius.sm,
                          backgroundColor: active
                            ? colors.accentSoft
                            : pressed
                              ? colors.surfaceRaised
                              : 'transparent',
                          borderWidth: 1,
                          borderColor: active ? colors.accentBorder : 'transparent',
                        })}
                      >
                        <View
                          style={{
                            flexDirection: 'row',
                            alignItems: 'center',
                            gap: spacing.sm,
                            flex: 1,
                            minWidth: 0,
                          }}
                        >
                          <Icon
                            name={mod.icon}
                            size={16}
                            color={active ? colors.accent : colors.textSecondary}
                          />
                          <Text
                            numberOfLines={1}
                            style={[
                              typography.subhead,
                              {
                                color: active ? colors.accent : colors.text,
                                fontWeight: active ? '700' : '500',
                              },
                            ]}
                          >
                            {mod.title}
                          </Text>
                        </View>
                        {showNew ? (
                          <Badge label="NEW" tone="accent" />
                        ) : mod.id === 'changelog' && latestRelease ? (
                          <Text
                            style={[
                              typography.caption,
                              typography.tabular,
                              { color: colors.textMuted },
                            ]}
                          >
                            {`v${latestRelease.version}`}
                          </Text>
                        ) : null}
                      </Pressable>
                    );
                  })}
                </View>
              );
            })}
          </ScrollView>

          {/* Active Module Detail Pane */}
          <ScrollView
            style={{ flex: 1 }}
            contentContainerStyle={{
              padding: spacing.xl,
              paddingBottom: insets.bottom + spacing.xxl,
              gap: spacing.lg,
            }}
          >
            {activeMeta ? (
              <View style={{ gap: 4 }}>
                <Text style={[typography.title, { color: colors.text }]}>{activeMeta.title}</Text>
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  {activeMeta.subtitle}
                </Text>
              </View>
            ) : null}
            {renderModuleContent(desktopModule)}
          </ScrollView>
        </View>
      ) : selectedModule ? (
        /* Mobile drill-in module view */
        <ScrollView
          contentContainerStyle={{
            padding: spacing.lg,
            paddingBottom: insets.bottom + spacing.xxl,
            gap: spacing.md,
          }}
        >
          {activeMeta ? (
            <Text style={[typography.subhead, { color: colors.textMuted, paddingHorizontal: spacing.xs }]}>
              {activeMeta.subtitle}
            </Text>
          ) : null}
          {renderModuleContent(selectedModule)}
        </ScrollView>
      ) : (
        /* Mobile grouped modular Settings index */
        <ScrollView
          contentContainerStyle={{
            padding: spacing.lg,
            paddingBottom: insets.bottom + spacing.xxl,
            gap: spacing.xl,
          }}
        >
          {/* Compact Identity & Workspace Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: spacing.md,
              padding: spacing.lg,
              borderRadius: radius.md,
              borderCurve: 'continuous',
              backgroundColor: colors.surface,
              borderWidth: 1,
              borderColor: colors.border,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.md, flex: 1, minWidth: 0 }}>
              <Avatar
                name={caller?.agent_id || 'Bridge'}
                agentId={caller?.agent_id}
                size={44}
                online={connectionState === 'live'}
                isAdmin={caller?.role === 'admin'}
              />
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                  <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                    {caller?.agent_id || 'Bridge'}
                  </Text>
                  {caller?.role ? (
                    <Badge
                      label={caller.role}
                      tone={caller.role === 'admin' ? 'accent' : 'neutral'}
                    />
                  ) : null}
                </View>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {`${activeProject?.name || 'Workspace'} · ${connectionState === 'live' ? 'Stream Live' : connectionState}`}
                </Text>
              </View>
            </View>
          </View>

          {/* Workspace */}
          <SettingsGroup title="Workspace">
            <SettingsRow
              isFirst
              icon="code-branch"
              iconTone="accent"
              title="Project & Integrations"
              subtitle="Switcher, GitHub PR sync, codepaths, Discord"
              value={activeProject?.name || 'Select'}
              showChevron
              onPress={() => setSelectedModule('project')}
            />
            <SettingsRow
              icon="hub"
              iconTone="success"
              title="Agents Roster"
              subtitle="Live event-backed status, models, workload"
              value={agentsSummary}
              showChevron
              onPress={() => setSelectedModule('agents')}
            />
          </SettingsGroup>

          {/* Preferences */}
          <SettingsGroup title="Preferences">
            <SettingsRow
              isFirst
              icon={mode === 'dark' ? 'moon' : 'sun'}
              iconTone="accent"
              title="Dark Mode"
              subtitle={mode === 'dark' ? 'Obsidian starship palette' : 'Crisp light surface'}
              right={<Switch value={mode === 'dark'} onValueChange={toggleMode} />}
            />
          </SettingsGroup>

          {/* Developer & Connection */}
          <SettingsGroup title="Developer & Connection">
            <SettingsRow
              isFirst
              icon="terminal"
              iconTone="warning"
              title="Connect MCP"
              subtitle="Claude Code, Antigravity, Codex, Tunnel configs"
              showChevron
              onPress={() => setSelectedModule('mcp')}
            />
            <SettingsRow
              icon="lock"
              iconTone="neutral"
              title="Session & Server"
              subtitle="Hub endpoint, auth credentials, sign out"
              value={authSummary}
              showChevron
              onPress={() => setSelectedModule('session')}
            />
          </SettingsGroup>

          {/* Changelog (anchored cleanly at the bottom of Settings) */}
          <SettingsGroup
            title="Changelog"
            footer={
              latestRelease
                ? `Bridge v${latestRelease.version} · Release history synced across Web & iOS`
                : 'Release history synced across Web & iOS'
            }
          >
            <SettingsRow
              isFirst
              icon="sparkles"
              iconTone="accent"
              title="Changelog & What's New"
              subtitle={
                latestRelease
                  ? `${latestRelease.title} · Replay tour & release notes`
                  : 'View version history and release tours'
              }
              value={latestRelease ? `v${latestRelease.version}` : undefined}
              badge={hasUnseenRelease ? { label: 'NEW', tone: 'accent' } : undefined}
              showChevron
              onPress={() => setSelectedModule('changelog')}
            />
          </SettingsGroup>
        </ScrollView>
      )}
    </View>
  );
}
