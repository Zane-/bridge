import { useRouter } from 'expo-router';
import React, { useCallback, useMemo, useState } from 'react';
import {
  Platform,
  Pressable,
  ScrollView,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { Icon } from '@/components/icon';
import { ModalHeader } from '@/components/modal-header';
import { formatClockTime } from '@/lib/format';
import {
  AgentsSettingsSection,
  AppearanceSettingsSection,
  ChangelogSettingsSection,
  DispatchConfigEditorSection,
  McpSettingsSection,
  NotificationsSettingsSection,
  ProjectSettingsSection,
  SessionSettingsSection,
  SETTINGS_CATEGORIES,
  SETTINGS_MODULES,
  SettingsGroup,
  SettingsRow,
  ThemeSegmentedControl,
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
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const { width } = useWindowDimensions();
  const isDesktop = width >= DESKTOP_BREAKPOINT;

  const {
    agents,
    agentTelemetry,
    projects,
    activeProject,
    caller,
    connectionState,
    lastSyncedAt,
    serverUrl,
    loading,
    refreshAll,
    devNoAuth,
    notificationPrefs,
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

  const onlineAgentCount = useMemo(() => agents.filter((a) => a.online).length, [agents]);

  const connectionMeta = useMemo(() => {
    const syncedText = lastSyncedAt ? `Synced ${formatClockTime(lastSyncedAt)}` : 'Awaiting sync';
    const hostLabel = serverUrl
      ? serverUrl.replace(/^https?:\/\//i, '').replace(/\/+$/, '')
      : 'Local Hub';
    switch (connectionState) {
      case 'live':
        return {
          dotColor: colors.success,
          bg: colors.successSoft,
          border: colors.successBorder,
          title: 'Hub Stream Live',
          detail: `${syncedText} · ${onlineAgentCount} agent${onlineAgentCount === 1 ? '' : 's'} online`,
          host: hostLabel,
        };
      case 'offline':
        return {
          dotColor: colors.danger,
          bg: colors.dangerSoft,
          border: colors.dangerBorder,
          title: 'Hub Offline',
          detail: `${syncedText} · Tap Refresh to reconnect`,
          host: hostLabel,
        };
      case 'reconnecting':
        return {
          dotColor: colors.warning,
          bg: colors.warningSoft,
          border: colors.warningBorder,
          title: 'Reconnecting…',
          detail: `${syncedText} · Restoring live stream`,
          host: hostLabel,
        };
      case 'connecting':
      default:
        return {
          dotColor: colors.warning,
          bg: colors.warningSoft,
          border: colors.warningBorder,
          title: 'Connecting…',
          detail: 'Establishing live event stream',
          host: hostLabel,
        };
    }
  }, [colors, connectionState, lastSyncedAt, onlineAgentCount, serverUrl]);

  const renderConnectionCard = (compact = false) => (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'space-between',
        gap: spacing.sm,
        paddingHorizontal: compact ? spacing.sm + 2 : spacing.md + 2,
        paddingVertical: compact ? spacing.sm : spacing.md,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        backgroundColor: connectionMeta.bg,
        borderWidth: 1,
        borderColor: connectionMeta.border,
      }}
    >
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm, flex: 1, minWidth: 0 }}>
        <View
          style={{
            width: 10,
            height: 10,
            borderRadius: 5,
            backgroundColor: connectionMeta.dotColor,
            flexShrink: 0,
          }}
        />
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <Text
            numberOfLines={1}
            style={[
              compact ? typography.subhead : typography.headline,
              { color: colors.text, fontWeight: '700' },
            ]}
          >
            {connectionMeta.title}
          </Text>
          <Text numberOfLines={1} style={[typography.caption, { color: colors.textSecondary }]}>
            {connectionMeta.detail}
          </Text>
          {!compact ? (
            <Text
              numberOfLines={1}
              style={[typography.mono, { fontSize: 11, color: colors.textMuted }]}
            >
              {connectionMeta.host}
            </Text>
          ) : null}
        </View>
      </View>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel="Refresh Hub connection"
        disabled={loading}
        onPress={() => void refreshAll()}
        style={({ pressed }) => ({
          flexDirection: 'row',
          alignItems: 'center',
          gap: 5,
          paddingHorizontal: spacing.sm + 2,
          paddingVertical: 6,
          borderRadius: radius.full,
          backgroundColor: colors.surface,
          borderWidth: 1,
          borderColor: colors.border,
          opacity: loading ? 0.65 : pressed ? 0.78 : 1,
          flexShrink: 0,
        })}
      >
        {loading ? (
          <BridgeLoader size="xs" tone="accent" accessibilityLabel="Refreshing" />
        ) : (
          <Icon name="refresh" size={13} color={colors.textSecondary} />
        )}
        {!compact ? (
          <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
            Refresh
          </Text>
        ) : null}
      </Pressable>
    </View>
  );

  const authSummary = devNoAuth
    ? 'Dev'
    : Platform.OS === 'web'
      ? 'Cookie'
      : 'SecureStore';

  const renderModuleContent = (moduleId: SettingsModuleId) => {
    switch (moduleId) {
      case 'project':
        return (
          <ProjectSettingsSection
            onOpenDispatchConfig={
              caller?.role === 'admin' ? () => setSelectedModule('dispatch-config') : undefined
            }
          />
        );
      case 'agents':
        return <AgentsSettingsSection />;
      case 'notifications':
        return <NotificationsSettingsSection />;
      case 'appearance':
        return <AppearanceSettingsSection />;
      case 'mcp':
        return <McpSettingsSection />;
      case 'dispatch-config':
        return <DispatchConfigEditorSection />;
      case 'session':
        return <SessionSettingsSection onSignedOut={handleSignedOut} />;
      case 'changelog':
        return <ChangelogSettingsSection onOpenTour={handleOpenTour} />;
    }
  };

  return (
    <View style={{ flex: 1, backgroundColor: colors.canvas }}>
      <ModalHeader
        title={!isDesktop && activeMeta ? activeMeta.title : 'Settings'}
        align={!isDesktop && activeMeta ? 'center' : 'left'}
        centerClearance={116}
        left={
          !isDesktop && selectedModule ? (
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
          ) : undefined
        }
        right={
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
        }
      />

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
            {/* Live Hub Connection Status Card */}
            {renderConnectionCard(true)}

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
                statusColor={connectionMeta.dotColor}
                isAdmin={caller?.role === 'admin'}
              />
              <View style={{ flex: 1, minWidth: 0 }}>
                <Text numberOfLines={1} style={[typography.headline, { color: colors.text }]}>
                  {caller?.agent_id || 'Bridge'}
                </Text>
                <Text numberOfLines={1} style={[typography.caption, { color: colors.textMuted }]}>
                  {activeProject?.name || 'Workspace'}
                </Text>
              </View>
            </View>

            {SETTINGS_CATEGORIES.map((cat) => {
              const mods = SETTINGS_MODULES.filter(
                (m) =>
                  m.category === cat.id &&
                  (m.id !== 'dispatch-config' || caller?.role === 'admin'),
              );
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
          {/* Live Hub Connection Status Card */}
          {renderConnectionCard(false)}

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
                statusColor={connectionMeta.dotColor}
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
                  {activeProject?.name || 'Workspace'}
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
              title="Projects"
              subtitle="Projects list, create GitHub repos, permissions"
              value={
                projects.length > 1
                  ? `${projects.length} projects`
                  : activeProject?.name || 'Manage'
              }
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
              icon="bell"
              iconTone="accent"
              title="Notifications"
              subtitle="iOS push for mentions, threads, PR merges, decisions"
              value={notificationPrefs?.enabled === false ? 'Off' : 'On'}
              showChevron
              onPress={() => setSelectedModule('notifications')}
            />
            <View
              style={{
                borderTopWidth: 1,
                borderTopColor: colors.borderSubtle,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.md,
                gap: spacing.xs + 2,
              }}
            >
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Theme
              </Text>
              <ThemeSegmentedControl />
            </View>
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
            {caller?.role === 'admin' ? (
              <SettingsRow
                icon="settings"
                iconTone="accent"
                title="Dispatch Config (TOML)"
                subtitle="Full dispatch.toml editor with live hot-reload"
                value="Advanced"
                showChevron
                onPress={() => setSelectedModule('dispatch-config')}
              />
            ) : null}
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
